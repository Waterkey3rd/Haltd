/**
 * Shared range statistics helper (SSOT for both `CursorInspector` and
 * `SelectionCapsule`):
 * - Instant synchronous stats from `streamBuffer` / `lastColumns` for 0ms UI feedback
 * - Debounced exact daemon `timeline.stats` query (automatically `viewId`-scoped
 *   for offline HLREC v3 Runs)
 */

import type { BackendSeriesStats, Client } from "../client";
import { NS, type TimelineState } from "./state";

export interface LocalRangeStats {
  count: number;
  min: number;
  max: number;
  mean: number;
  rms: number;
  p2p: number;
}

/** Compute instant local range stats from in-memory `StreamBuffer` or last query columns. */
export function computeLocalRangeStats(
  state: Pick<TimelineState, "streamBuffer" | "lastColumns">,
  seriesId: number,
  t0Sec: number,
  t1Sec: number,
): LocalRangeStats | null {
  const lo = Math.min(t0Sec, t1Sec);
  const hi = Math.max(t0Sec, t1Sec);
  if (!(hi > lo)) return null;

  let count = 0;
  let min = Infinity;
  let max = -Infinity;
  let sum = 0;
  let sumSq = 0;

  const win = state.streamBuffer.getWindow(seriesId, lo, hi);
  if (win && win.end > win.start) {
    for (let i = win.start; i < win.end; i++) {
      const t = win.ts[i];
      if (t < lo || t > hi) continue;
      const v = win.vs[i];
      if (!Number.isFinite(v)) continue;
      count++;
      if (v < min) min = v;
      if (v > max) max = v;
      sum += v;
      sumSq += v * v;
    }
  } else if (state.lastColumns) {
    const col = state.lastColumns.result.series.get(seriesId);
    const xs = state.lastColumns.xs;
    if (col && xs.length > 0) {
      const len = Math.min(xs.length, col.min.length, col.max.length);
      for (let i = 0; i < len; i++) {
        const t = xs[i];
        if (t < lo || t > hi) continue;
        const loV = col.min[i];
        const hiV = col.max[i];
        if (!Number.isFinite(loV) || !Number.isFinite(hiV)) continue;
        const mid = (loV + hiV) * 0.5;
        count++;
        if (loV < min) min = loV;
        if (hiV > max) max = hiV;
        sum += mid;
        sumSq += mid * mid;
      }
    }
  }

  if (count === 0) return null;
  return {
    count,
    min,
    max,
    mean: sum / count,
    rms: Math.sqrt(sumSq / count),
    p2p: max - min,
  };
}

/** Clamp floating capsule coordinates within workspace bounds with safe margins. */
export function clampCapsulePosition(
  anchorX: number,
  anchorY: number,
  capsuleW: number,
  capsuleH: number,
  boundsW: number,
  boundsH: number,
  pad = 8,
): { left: number; top: number } {
  const maxLeft = Math.max(pad, boundsW - capsuleW - pad);
  const left = Math.max(pad, Math.min(maxLeft, Math.round(anchorX - capsuleW * 0.5)));
  const preferTop = anchorY - capsuleH - 10;
  const top =
    preferTop >= pad
      ? Math.round(preferTop)
      : Math.max(pad, Math.min(Math.max(pad, boundsH - capsuleH - pad), Math.round(anchorY + 12)));
  return { left, top };
}

let statsClient: Client | null = null;
let statsTimer: number | undefined;
let statsSeq = 0;
const statsListeners = new Set<() => void>();

export function bindRangeStatsClient(client: Client): void {
  statsClient = client;
}

export function onRangeStatsUpdated(listener: () => void): () => void {
  statsListeners.add(listener);
  return () => statsListeners.delete(listener);
}

/** Debounced exact daemon `timeline.stats` fetch (viewId-scoped for offline Runs). */
export function scheduleBackendRangeStats(
  state: TimelineState,
  visibleIds: readonly number[],
  onAfterUpdate?: () => void,
): void {
  if (!statsClient || state.cursorA === null || state.cursorB === null || visibleIds.length === 0) {
    if (state.cursorRangeStatsKey !== "") {
      state.cursorRangeStatsKey = "";
      state.cursorRangeStats.clear();
    }
    return;
  }
  const loSec = Math.min(state.cursorA, state.cursorB);
  const hiSec = Math.max(state.cursorA, state.cursorB);
  if (hiSec - loSec <= 1e-9) return;
  const t0Ns = Math.round(loSec * NS);
  const t1Ns = Math.round(hiSec * NS);
  if (t1Ns <= t0Ns) return;

  const offlineViewId = state.offlineView?.viewId;
  const key = `${visibleIds.join(",")}|${t0Ns}|${t1Ns}|${state.lastRevision}|${offlineViewId ?? "live"}`;
  if (key === state.cursorRangeStatsKey) return;
  state.cursorRangeStatsKey = key;

  if (statsTimer !== undefined) {
    window.clearTimeout(statsTimer);
  }
  const client = statsClient;
  const reqSeq = ++statsSeq;
  statsTimer = window.setTimeout(() => {
    statsTimer = undefined;
    void client
      .call<{ stats: BackendSeriesStats[] }>("timeline.stats", {
        seriesIds: visibleIds,
        t0: t0Ns,
        t1: t1Ns,
        ...(offlineViewId !== undefined ? { viewId: offlineViewId } : {}),
      })
      .then((reply) => {
        if (reqSeq !== statsSeq) return;
        state.cursorRangeStats.clear();
        for (const item of reply.stats ?? []) {
          state.cursorRangeStats.set(item.seriesId, item);
        }
        onAfterUpdate?.();
        for (const listener of statsListeners) listener();
      })
      .catch(() => {
        // Reconnecting or playback source changed; next update retries.
      });
  }, 60);
}
