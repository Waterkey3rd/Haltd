import { describe, expect, it } from "vitest";
import { parseSamplesFrame, parseSpectrumFrame, type QueryResult } from "../client";
import { WIRE } from "../protocol";
import { LiveClockPll, MAX_RING_CAPACITY, StreamBuffer } from "./streamBuffer";

function buildKind1V1Frame(
  blocks: Array<{ seriesId: number; tsNs: bigint[]; vs: number[] }>,
): ArrayBuffer {
  let totalBytes = 4;
  for (const b of blocks) {
    totalBytes += 20 + b.tsNs.length * 16;
  }
  const buf = new ArrayBuffer(totalBytes);
  const view = new DataView(buf);
  view.setUint8(0, WIRE.KIND_SAMPLES);
  view.setUint8(1, 1);
  view.setUint16(2, blocks.length, true);
  let offset = 4;
  for (const b of blocks) {
    const n = b.tsNs.length;
    view.setUint32(offset, b.seriesId, true);
    view.setUint32(offset + 4, n, true);
    view.setBigInt64(offset + 8, n > 0 ? b.tsNs[0] : 0n, true);
    view.setUint32(offset + 16, 0, true);
    const dataAt = offset + 20;
    for (let i = 0; i < n; i++) {
      view.setBigInt64(dataAt + i * 8, b.tsNs[i], true);
      view.setFloat64(dataAt + n * 8 + i * 8, b.vs[i], true);
    }
    offset = dataAt + n * 16;
  }
  return buf;
}

function buildKind1V2Frame(
  blocks: Array<{ seriesId: number; tsNs: bigint[]; vs: number[] }>,
): ArrayBuffer {
  let totalBytes = 8;
  for (const b of blocks) {
    totalBytes += 24 + b.tsNs.length * 16;
  }
  const buf = new ArrayBuffer(totalBytes);
  const view = new DataView(buf);
  view.setUint8(0, WIRE.KIND_SAMPLES);
  view.setUint8(1, WIRE.VERSION);
  view.setUint16(2, blocks.length, true);
  view.setUint32(4, 0, true);
  let offset = 8;
  for (const b of blocks) {
    const n = b.tsNs.length;
    view.setUint32(offset, b.seriesId, true);
    view.setUint32(offset + 4, n, true);
    view.setBigInt64(offset + 8, n > 0 ? b.tsNs[0] : 0n, true);
    view.setUint32(offset + 16, 0, true);
    view.setUint32(offset + 20, 0, true);
    const dataAt = offset + 24;
    for (let i = 0; i < n; i++) {
      view.setBigInt64(dataAt + i * 8, b.tsNs[i], true);
      view.setFloat64(dataAt + n * 8 + i * 8, b.vs[i], true);
    }
    offset = dataAt + n * 16;
  }
  return buf;
}

function buildSpectrumFrame(
  seriesId: number,
  harmonics: Array<{ order: number; freqHz: number; amplitude: number }>,
  amplitudes: number[],
): ArrayBuffer {
  const nHarm = harmonics.length;
  const bins = amplitudes.length;
  const harmBytes = nHarm * 14;
  const ampOffset = (56 + harmBytes + 7) & ~7;
  const buf = new ArrayBuffer(ampOffset + bins * 4);
  const view = new DataView(buf);
  view.setUint8(0, WIRE.KIND_SPECTRUM);
  view.setUint8(1, WIRE.VERSION);
  view.setUint32(4, 42, true);
  view.setUint32(8, seriesId, true);
  view.setUint32(12, bins, true);
  view.setUint32(16, 1, true); // JITTER flag
  view.setUint16(20, nHarm, true);
  view.setUint16(22, 3, true); // averages
  view.setFloat64(24, 10.0, true); // dfHz
  view.setFloat64(32, 10_000.0, true); // fsHz
  view.setFloat64(40, 500.0, true); // f0Hz
  view.setFloat32(48, 1.25, true); // f0Amp
  view.setFloat32(52, 0.05, true); // thd
  let off = 56;
  for (const h of harmonics) {
    view.setFloat64(off, h.freqHz, true);
    off += 8;
  }
  for (const h of harmonics) {
    view.setFloat32(off, h.amplitude, true);
    off += 4;
  }
  for (const h of harmonics) {
    view.setUint16(off, h.order, true);
    off += 2;
  }
  for (let i = 0; i < bins; i++) {
    view.setFloat32(ampOffset + i * 4, amplitudes[i], true);
  }
  return buf;
}

describe("binary frame parsers", () => {
  it("decodes wire v1 fallback and strictly 8-byte aligned wire v2 KIND_SAMPLES frames", () => {
    const blocks = [
      {
        seriesId: 1,
        tsNs: [1_000_000_000n, 1_001_000_000n, 1_002_000_000n],
        vs: [10.5, 20.5, 30.5],
      },
      {
        seriesId: 2,
        tsNs: [1_000_000_000n, 1_001_000_000n],
        vs: [-1.25, -2.5],
      },
    ];
    for (const buf of [buildKind1V1Frame(blocks), buildKind1V2Frame(blocks)]) {
      const batches = parseSamplesFrame(buf);
      expect(batches).toHaveLength(2);
      expect(batches[0].seriesId).toBe(1);
      expect(Array.from(batches[0].ts)).toEqual([1.0, 1.001, 1.002]);
      expect(Array.from(batches[0].vs)).toEqual([10.5, 20.5, 30.5]);
      expect(batches[1].seriesId).toBe(2);
      expect(Array.from(batches[1].ts)).toEqual([1.0, 1.001]);
      expect(Array.from(batches[1].vs)).toEqual([-1.25, -2.5]);
    }
  });

  it("decodes 8-byte aligned KIND_SPECTRUM frames with odd harmonic counts", () => {
    const buf = buildSpectrumFrame(
      7,
      [
        { order: 1, freqHz: 500, amplitude: 1.25 },
        { order: 2, freqHz: 1000, amplitude: 0.25 },
        { order: 3, freqHz: 1500, amplitude: 0.1 },
      ],
      [0.01, 0.5, 1.25, 0.2],
    );
    const spec = parseSpectrumFrame(buf);
    expect(spec.seriesId).toBe(7);
    expect(spec.bins).toBe(4);
    expect(spec.flags).toBe(1);
    expect(spec.averages).toBe(3);
    expect(spec.dfHz).toBe(10);
    expect(spec.fsHz).toBe(10_000);
    expect(spec.f0Hz).toBe(500);
    expect(spec.f0Amp).toBeCloseTo(1.25, 5);
    expect(spec.thd).toBeCloseTo(0.05, 5);
    expect(spec.harmonics).toHaveLength(3);
    expect(spec.harmonics[2].order).toBe(3);
    expect(spec.harmonics[2].freqHz).toBe(1500);
    expect(spec.amplitudes[2]).toBeCloseTo(1.25, 5);
  });
});

describe("StreamBuffer", () => {
  it("appends batches, seeds earlier raw history without duplicates, and binary-searches values", () => {
    const buffer = new StreamBuffer();
    buffer.appendBatches([
      {
        seriesId: 1,
        ts: new Float64Array([1.003, 1.004, 1.005]),
        vs: new Float64Array([30, 40, 50]),
      },
    ]);

    const rawResult: QueryResult = {
      raw: true,
      revision: 10,
      t0: 1_000_000_000,
      t1: 1_004_000_000,
      columns: 4,
      rawXs: new Float64Array([1.0, 1.001, 1.002, 1.003]),
      series: new Map([
        [
          1,
          {
            min: new Float64Array([0, 10, 20, 30]),
            max: new Float64Array([0, 10, 20, 30]),
          },
        ],
      ]),
    };
    buffer.seedFromRawResult(rawResult, [1, 2]);
    expect(buffer.canServe([1, 2], 1.0, 1.0)).toBe(true);
    expect(buffer.canServe([1, 2], 0.5, 0.5)).toBe(false);
    expect(buffer.valueAt(1, 1.0012)).toBe(10);
    expect(buffer.valueAt(1, 1.0049)).toBe(50);
    expect(buffer.lastValue(1)).toBe(50);
    expect(buffer.lastValue(2)).toBeNull();
  });

  it("caps live tail at MAX_RING_CAPACITY and returns contiguous windows across wrap-around", () => {
    const buffer = new StreamBuffer();
    const total = MAX_RING_CAPACITY + 5_000;
    const ts = new Float64Array(total);
    const vs = new Float64Array(total);
    for (let i = 0; i < total; i++) {
      ts[i] = i * 0.001;
      vs[i] = i;
    }
    buffer.appendBatches([{ seriesId: 7, ts, vs }]);

    expect(buffer.seriesLength(7)).toBe(MAX_RING_CAPACITY);
    // Evicted history falls back to backend LOD queries.
    expect(buffer.canServe([7], 0, 0)).toBe(false);
    // Recent tail is served directly from the ring.
    const latest = ts[total - 1];
    expect(buffer.canServe([7], latest - 10, 0)).toBe(true);

    // Extract a window spanning across the physical wrap-around boundary.
    const win = buffer.getWindow(7, latest - 12, latest, 0);
    expect(win).not.toBeNull();
    if (!win) return;
    expect(win.end - win.start).toBeGreaterThan(10_000);
    for (let i = win.start + 1; i < win.end; i++) {
      expect(win.ts[i]).toBeGreaterThan(win.ts[i - 1]);
      expect(win.vs[i]).toBe(win.vs[i - 1] + 1);
    }
  });
});

describe("LiveClockPll", () => {
  it("advances smoothly with VSync frames and clamps behind HSS tip without stepping", () => {
    const pll = new LiveClockPll();
    const v0 = pll.step(10.0, 1000, 9.97, true);
    expect(v0).toBeCloseTo(9.96, 3);
    const v1 = pll.step(10.016, 1016, 9.985, true);
    const v2 = pll.step(10.032, 1032, 10.0, true);
    expect(v1).toBeGreaterThan(v0);
    expect(v2).toBeGreaterThan(v1);
    expect(v2 - v1).toBeCloseTo(0.016, 2);
  });
});

it("keeps offline history across live resets without advancing the live clock", () => {
  const buffer = new StreamBuffer();
  const ts = Float64Array.from({ length: MAX_RING_CAPACITY + 100 }, (_, i) => i);
  buffer.mountTrace(-1000, ts, ts);
  expect(buffer.latestTimeSec).toBe(0);
  buffer.clear();
  expect(buffer.valueAt(-1000, 1)).toBe(1);
  expect(buffer.getWindow(-1000, 0, 10)?.start).toBe(0);
  expect(buffer.lastValue(-1000)).toBe(ts.length - 1);
  buffer.retainSeries([]);
  expect(buffer.hasTrace(-1000)).toBe(false);
});
