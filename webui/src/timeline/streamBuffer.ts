import type { QueryResult, SampleBatch } from "../client";
import { FOLLOW_LAG_S } from "./math";

const INITIAL_RING_CAPACITY = 4_096;
/**
 * Cap each channel's client-side live tail to 32,768 samples (~512 KiB/channel,
 * ~8 MiB across 16 channels). Wider spans fall through to backend `.hlidx` LOD queries.
 */
export const MAX_RING_CAPACITY = 32_768;

export interface SeriesSampleWindow {
  readonly ts: Float64Array;
  readonly vs: Float64Array;
  readonly start: number;
  readonly end: number;
}

class OfflineTrace {
  constructor(
    readonly ts: Float64Array,
    readonly vs: Float64Array,
  ) {}

  private lowerBound(t: number): number {
    let lo = 0;
    let hi = this.ts.length;
    while (lo < hi) {
      const mid = (lo + hi) >>> 1;
      if (this.ts[mid] < t) lo = mid + 1;
      else hi = mid;
    }
    return lo;
  }

  window(t0: number, t1: number): SeriesSampleWindow | null {
    const { ts, vs } = this;
    if (!ts.length || t1 < ts[0] || t0 > ts[ts.length - 1]) return null;
    return {
      ts,
      vs,
      start: Math.max(0, this.lowerBound(t0) - 1),
      end: Math.min(ts.length, this.lowerBound(t1) + 1),
    };
  }

  valueAt(t: number): number | null {
    const i = this.lowerBound(t);
    if (i >= this.ts.length || t < this.ts[0]) return null;
    return this.vs[i > 0 && t - this.ts[i - 1] <= this.ts[i] - t ? i - 1 : i];
  }
}

class SeriesRing {
  private capacity = INITIAL_RING_CAPACITY;
  private capMask = INITIAL_RING_CAPACITY - 1;
  private ts = new Float64Array(INITIAL_RING_CAPACITY);
  private vs = new Float64Array(INITIAL_RING_CAPACITY);
  private baseIndex = 0;
  private total = 0;
  coveredFromSec = Infinity;

  get length(): number {
    return this.total - this.baseIndex;
  }

  atTime(logicalIdx: number): number {
    return this.ts[(this.baseIndex + logicalIdx) & this.capMask];
  }

  atVal(logicalIdx: number): number {
    return this.vs[(this.baseIndex + logicalIdx) & this.capMask];
  }

  firstTime(): number {
    return this.length > 0 ? this.atTime(0) : Infinity;
  }

  lastTime(): number {
    return this.length > 0 ? this.atTime(this.length - 1) : -Infinity;
  }

  lastValue(): number | null {
    return this.length > 0 ? this.atVal(this.length - 1) : null;
  }

  private growToFit(incoming: number): void {
    const needed = this.length + incoming;
    if (needed <= this.capacity || this.capacity >= MAX_RING_CAPACITY) {
      return;
    }
    let nextCap = this.capacity;
    while (nextCap < needed && nextCap < MAX_RING_CAPACITY) {
      nextCap = Math.min(MAX_RING_CAPACITY, nextCap * 2);
    }
    const len = this.length;
    const nextTs = new Float64Array(nextCap);
    const nextVs = new Float64Array(nextCap);
    for (let i = 0; i < len; i++) {
      const slot = (this.baseIndex + i) & this.capMask;
      nextTs[i] = this.ts[slot];
      nextVs[i] = this.vs[slot];
    }
    this.ts = nextTs;
    this.vs = nextVs;
    this.capacity = nextCap;
    this.capMask = nextCap - 1;
    this.baseIndex = 0;
    this.total = len;
  }

  append(tsIn: Float64Array, vsIn: Float64Array): void {
    const count = Math.min(tsIn.length, vsIn.length);
    if (count === 0) return;
    this.growToFit(count);
    let evicted = false;
    for (let i = 0; i < count; i++) {
      const t = tsIn[i];
      if (this.length > 0 && t <= this.lastTime()) {
        continue;
      }
      if (this.length >= this.capacity) {
        this.baseIndex++;
        evicted = true;
      }
      const slot = this.total & this.capMask;
      this.ts[slot] = t;
      this.vs[slot] = vsIn[i];
      this.total++;
    }
    if (evicted && this.length > 0) {
      this.coveredFromSec = Math.max(this.coveredFromSec, this.firstTime());
    }
  }

  seedRaw(rawXs: Float64Array, rawVs: Float64Array, windowStartSec: number): void {
    const count = Math.min(rawXs.length, rawVs.length);
    if (this.length === 0) {
      if (count > 0) {
        this.append(rawXs, rawVs);
      }
      this.coveredFromSec =
        this.length >= MAX_RING_CAPACITY
          ? this.firstTime()
          : Math.min(this.coveredFromSec, windowStartSec);
      return;
    }

    const firstExisting = this.firstTime();
    let prefixLen = 0;
    while (prefixLen < count && rawXs[prefixLen] < firstExisting) {
      prefixLen++;
    }
    if (prefixLen === 0) {
      this.coveredFromSec = Math.min(this.coveredFromSec, windowStartSec);
      return;
    }

    const curLen = this.length;
    const combinedLen = Math.min(MAX_RING_CAPACITY, prefixLen + curLen);
    const keepPrefix = Math.max(0, combinedLen - curLen);
    const prefixStart = prefixLen - keepPrefix;
    let nextCap = this.capacity;
    while (nextCap < combinedLen && nextCap < MAX_RING_CAPACITY) {
      nextCap = Math.min(MAX_RING_CAPACITY, nextCap * 2);
    }
    const nextTs = new Float64Array(nextCap);
    const nextVs = new Float64Array(nextCap);
    let writeIdx = 0;
    for (let i = prefixStart; i < prefixLen; i++) {
      nextTs[writeIdx] = rawXs[i];
      nextVs[writeIdx] = rawVs[i];
      writeIdx++;
    }
    for (let i = 0; i < curLen; i++) {
      const slot = (this.baseIndex + i) & this.capMask;
      nextTs[writeIdx] = this.ts[slot];
      nextVs[writeIdx] = this.vs[slot];
      writeIdx++;
    }
    this.ts = nextTs;
    this.vs = nextVs;
    this.capacity = nextCap;
    this.capMask = nextCap - 1;
    this.baseIndex = 0;
    this.total = writeIdx;
    this.coveredFromSec =
      prefixStart > 0 ? this.firstTime() : Math.min(this.coveredFromSec, windowStartSec);
  }

  /** Smallest logical index in `[fromLogical, highLogical]` with `atTime(i) >= tSec`. */
  lowerBoundIn(fromLogical: number, highLogical: number, tSec: number): number {
    let lo = fromLogical;
    let hi = highLogical;
    while (lo < hi) {
      const mid = (lo + hi) >>> 1;
      if (this.atTime(mid) < tSec) {
        lo = mid + 1;
      } else {
        hi = mid;
      }
    }
    return lo;
  }

  valueAt(tSec: number): number | null {
    const len = this.length;
    if (len === 0) return null;
    const idx = this.lowerBoundIn(0, len, tSec);
    if (idx === 0) return this.atVal(0);
    if (idx >= len) return this.atVal(len - 1);
    const prevIdx = idx - 1;
    const best =
      Math.abs(this.atTime(prevIdx) - tSec) <= Math.abs(this.atTime(idx) - tSec) ? prevIdx : idx;
    return this.atVal(best);
  }

  /**
   * Returns a contiguous view of samples covering `[t0, t1]` (padded by 1 sample on each
   * side for edge continuity). Zero-copy when the range does not cross the ring boundary;
   * otherwise stitches the two physical segments into `scratch`.
   */
  extractWindow(
    t0: number,
    t1: number,
    getScratch: (len: number) => { ts: Float64Array; vs: Float64Array },
  ): SeriesSampleWindow | null {
    const len = this.length;
    if (len === 0) return null;
    const lo = this.lowerBoundIn(0, len, t0);
    const hi = this.lowerBoundIn(lo, len, t1);
    const start = lo > 0 ? lo - 1 : 0;
    const end = hi < len ? hi + 1 : len;
    const count = end - start;
    if (count <= 0) return null;

    const physStart = (this.baseIndex + start) & this.capMask;
    if (physStart + count <= this.capacity) {
      return {
        ts: this.ts,
        vs: this.vs,
        start: physStart,
        end: physStart + count,
      };
    }

    const firstChunk = this.capacity - physStart;
    const secondChunk = count - firstChunk;
    const scratch = getScratch(count);
    scratch.ts.set(this.ts.subarray(physStart, this.capacity), 0);
    scratch.ts.set(this.ts.subarray(0, secondChunk), firstChunk);
    scratch.vs.set(this.vs.subarray(physStart, this.capacity), 0);
    scratch.vs.set(this.vs.subarray(0, secondChunk), firstChunk);
    return {
      ts: scratch.ts,
      vs: scratch.vs,
      start: 0,
      end: count,
    };
  }
}

/**
 * Lightweight client-side live tail buffer (<= 32,768 samples per series) fed by
 * `KIND_SAMPLES` pushes and seeded on demand from `KIND_QUERY_RAW`.
 * Any history beyond the live tail is served by the backend `.hlidx` replay engine.
 */
export class StreamBuffer {
  private readonly offline = new Map<number, OfflineTrace>();
  private readonly rings = new Map<number, SeriesRing>();
  private readonly wrapScratches: Array<{ ts: Float64Array; vs: Float64Array }> = [];
  private seeded = false;
  latestTimeSec = 0;
  earliestTimeSec = Infinity;

  isSeeded(): boolean {
    return this.seeded;
  }

  markSeeded(value = true): void {
    this.seeded = value;
  }

  clear(): void {
    this.rings.clear();
    this.wrapScratches.length = 0;
    this.seeded = false;
    this.latestTimeSec = 0;
    this.earliestTimeSec = Infinity;
  }

  retainSeries(ids: Iterable<number>): void {
    const keep = new Set(ids);
    for (const id of this.offline.keys()) {
      if (!keep.has(id)) this.offline.delete(id);
    }
    for (const id of this.rings.keys()) {
      if (!keep.has(id)) {
        this.rings.delete(id);
      }
    }
    if (keep.size === 0) {
      this.seeded = false;
    }
    this.recomputeBounds();
  }

  private recomputeBounds(): void {
    let latest = 0;
    let earliest = Infinity;
    for (const ring of this.rings.values()) {
      if (ring.length > 0) {
        latest = Math.max(latest, ring.lastTime());
        earliest = Math.min(earliest, ring.firstTime());
      }
    }
    this.latestTimeSec = latest;
    this.earliestTimeSec = earliest;
  }

  private getWrapScratch(slot: number, len: number): { ts: Float64Array; vs: Float64Array } {
    let entry = this.wrapScratches[slot];
    if (!entry || entry.ts.length < len) {
      const cap = Math.min(MAX_RING_CAPACITY, Math.max(len, 1024));
      entry = { ts: new Float64Array(cap), vs: new Float64Array(cap) };
      this.wrapScratches[slot] = entry;
    }
    return entry;
  }

  appendBatches(batches: readonly SampleBatch[]): void {
    for (const batch of batches) {
      let ring = this.rings.get(batch.seriesId);
      if (!ring) {
        ring = new SeriesRing();
        this.rings.set(batch.seriesId, ring);
      }
      ring.append(batch.ts, batch.vs);
      if (ring.length > 0) {
        this.latestTimeSec = Math.max(this.latestTimeSec, ring.lastTime());
        this.earliestTimeSec = Math.min(this.earliestTimeSec, ring.firstTime());
      }
    }
  }

  seedFromRawResult(result: QueryResult, queriedIds?: readonly number[]): void {
    if (!result.raw || !result.rawXs) return;
    const windowStartSec = result.t0 / 1e9;
    const rawXs = result.rawXs;
    const ids = queriedIds ?? [...result.series.keys()];
    for (const id of ids) {
      let ring = this.rings.get(id);
      if (!ring) {
        ring = new SeriesRing();
        this.rings.set(id, ring);
      }
      const data = result.series.get(id);
      if (data && rawXs.length > 0) {
        ring.seedRaw(rawXs, data.max, windowStartSec);
      } else {
        ring.coveredFromSec = Math.min(ring.coveredFromSec, windowStartSec);
      }
    }
    this.seeded = true;
    this.recomputeBounds();
  }

  /** Offline results are immutable and independent of the live clock and ring eviction. */
  mountTrace(seriesId: number, ts: Float64Array, vs: Float64Array): void {
    this.offline.set(seriesId, new OfflineTrace(ts, vs));
  }

  hasTrace(seriesId: number): boolean {
    return this.offline.has(seriesId);
  }

  canServe(seriesIds: readonly number[], t0: number, historyStart: number): boolean {
    if (seriesIds.length === 0) return false;
    const needFrom = Math.max(t0, historyStart);
    for (const id of seriesIds) {
      if (this.offline.has(id)) continue;
      const ring = this.rings.get(id);
      if (!ring) return false;
      const coveredFrom = Math.min(ring.coveredFromSec, ring.firstTime());
      if (coveredFrom > needFrom + 0.005) return false;
    }
    return true;
  }

  getWindow(seriesId: number, t0: number, t1: number, scratchSlot = 0): SeriesSampleWindow | null {
    const trace = this.offline.get(seriesId);
    if (trace) return trace.window(t0, t1);
    const ring = this.rings.get(seriesId);
    if (!ring) return null;
    return ring.extractWindow(t0, t1, (len) => this.getWrapScratch(scratchSlot, len));
  }

  seriesLength(seriesId: number): number {
    return this.offline.get(seriesId)?.ts.length ?? this.rings.get(seriesId)?.length ?? 0;
  }

  valueAt(seriesId: number, tSec: number): number | null {
    return (
      this.offline.get(seriesId)?.valueAt(tSec) ?? this.rings.get(seriesId)?.valueAt(tSec) ?? null
    );
  }

  lastValue(seriesId: number): number | null {
    return this.offline.get(seriesId)?.vs.at(-1) ?? this.rings.get(seriesId)?.lastValue() ?? null;
  }
}

/**
 * Phase-locked live clock that advances `viewEnd` smoothly on each display VSync
 * without quantizing to data arrival ticks or jumping across network jitter.
 */
export class LiveClockPll {
  private viewEndSec = 0;
  private lastFrameMs = 0;
  private active = false;

  reset(): void {
    this.active = false;
    this.lastFrameMs = 0;
  }

  step(
    nowSec: number,
    frameTimeMs: number,
    latestStreamTimeSec: number,
    hasFastHss: boolean,
  ): number {
    let desired = nowSec - FOLLOW_LAG_S;
    if (hasFastHss && latestStreamTimeSec > 0 && Math.abs(desired - latestStreamTimeSec) < 0.12) {
      desired = Math.min(desired, latestStreamTimeSec - 0.002);
    }

    const frameDtSec = this.lastFrameMs > 0 ? (frameTimeMs - this.lastFrameMs) / 1000 : 0;
    this.lastFrameMs = frameTimeMs;

    if (
      !this.active ||
      frameDtSec <= 0 ||
      frameDtSec > 0.12 ||
      Math.abs(desired - this.viewEndSec) > 0.2
    ) {
      this.viewEndSec = desired;
      this.active = true;
      return this.viewEndSec;
    }

    const error = desired - this.viewEndSec;
    const gain = Math.max(0.85, Math.min(1.15, 1 + error * 6));
    this.viewEndSec += frameDtSec * gain;
    return this.viewEndSec;
  }
}
