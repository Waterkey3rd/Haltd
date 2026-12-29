import { describe, expect, it } from "vitest";
import type { SpectrumResult } from "../../client";
import { findNearestHarmonic, formatHz, resolveFftWindowSec, updatePeakHoldBuffer } from "./core";

describe("built-in FFT plugin helpers", () => {
  it("formats frequencies across Hz, kHz, and MHz", () => {
    expect(formatHz(0)).toBe("—");
    expect(formatHz(50)).toBe("50.00 Hz");
    expect(formatHz(2500)).toBe("2.500 kHz");
    expect(formatHz(1_500_000)).toBe("1.500 MHz");
  });

  it("resolves visible vs cursor A..B analysis windows", () => {
    const ctx = {
      viewRange: { t0Sec: 1, t1Sec: 6 },
      cursors: { sSec: null, aSec: 4.5, bSec: 2.0 },
    };
    expect(resolveFftWindowSec(ctx, "visible")).toEqual({ t0Sec: 1, t1Sec: 6 });
    expect(resolveFftWindowSec(ctx, "cursors")).toEqual({ t0Sec: 2.0, t1Sec: 4.5 });
  });

  it("accumulates peak-hold envelopes and resets when bin geometry changes", () => {
    const mk = (amps: number[], dfHz = 10): SpectrumResult => ({
      seriesId: 1,
      bins: amps.length,
      dfHz,
      fsHz: 1000,
      f0Hz: 50,
      f0Amp: 1,
      thd: 0.01,
      averages: 1,
      flags: 0,
      harmonics: [],
      amplitudes: new Float32Array(amps),
    });
    const r1 = updatePeakHoldBuffer({ buffer: null, key: "" }, mk([1, 2, 3]));
    const r2 = updatePeakHoldBuffer(r1, mk([0.5, 4, 2]));
    expect(Array.from(r2.buffer)).toEqual([1, 4, 3]);

    const r3 = updatePeakHoldBuffer(r2, mk([0.2, 0.3, 0.4], 20));
    expect(Array.from(r3.buffer).map((v) => Number(v.toFixed(2)))).toEqual([0.2, 0.3, 0.4]);
  });

  it("snaps hover cursor to the closest harmonic within radius", () => {
    const snapped = findNearestHarmonic(
      [
        { freqHz: 100, amplitude: 1.0, order: 1 },
        { freqHz: 200, amplitude: 0.2, order: 2 },
      ],
      104,
      0,
      500,
      10,
      (hz) => hz,
    );
    expect(snapped?.order).toBe(1);
  });
});
