/** Pure computation & formatting helpers for the sandboxed FFT spectrum plugin. */

import type { SpectrumHarmonic, SpectrumResult } from "../../client";
import type { HostContextSnapshot } from "../../timeline/plugins/bridge";

export function formatHz(hz: number): string {
  if (!Number.isFinite(hz) || hz <= 0) return "—";
  if (hz >= 1e6) return `${(hz / 1e6).toFixed(3)} MHz`;
  if (hz >= 1e3) return `${(hz / 1e3).toFixed(3)} kHz`;
  return `${hz.toFixed(2)} Hz`;
}

export function resolveFftWindowSec(
  ctx: Pick<HostContextSnapshot, "viewRange" | "cursors">,
  rangeMode: "visible" | "cursors",
): { t0Sec: number; t1Sec: number } {
  if (rangeMode === "cursors" && ctx.cursors.aSec !== null && ctx.cursors.bSec !== null) {
    return {
      t0Sec: Math.min(ctx.cursors.aSec, ctx.cursors.bSec),
      t1Sec: Math.max(ctx.cursors.aSec, ctx.cursors.bSec),
    };
  }
  return { t0Sec: ctx.viewRange.t0Sec, t1Sec: ctx.viewRange.t1Sec };
}

export function updatePeakHoldBuffer(
  prev: { buffer: Float32Array | null; key: string },
  spec: SpectrumResult,
): { buffer: Float32Array; key: string } {
  const key = `${spec.seriesId}|${spec.bins}|${spec.dfHz.toPrecision(6)}`;
  if (!prev.buffer || prev.buffer.length !== spec.bins || prev.key !== key) {
    return { buffer: new Float32Array(spec.amplitudes), key };
  }
  const next = prev.buffer;
  for (let i = 0; i < spec.bins; i++) {
    if (spec.amplitudes[i] > next[i]) {
      next[i] = spec.amplitudes[i];
    }
  }
  return { buffer: next, key };
}

export function findNearestHarmonic(
  harmonics: readonly SpectrumHarmonic[],
  rawPx: number,
  fMin: number,
  fMax: number,
  snapRadiusPx: number,
  freqToPx: (hz: number) => number,
): SpectrumHarmonic | null {
  let snapped: SpectrumHarmonic | null = null;
  let bestDistPx = snapRadiusPx;
  for (const h of harmonics) {
    if (h.freqHz < fMin || h.freqHz > fMax) continue;
    const dist = Math.abs(freqToPx(h.freqHz) - rawPx);
    if (dist < bestDistPx) {
      bestDistPx = dist;
      snapped = h;
    }
  }
  return snapped;
}
