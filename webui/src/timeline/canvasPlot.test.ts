import { describe, expect, it } from "vitest";
import { ampToDb, formatFreqLabel, logFreqTicks, niceRange, niceTicks } from "./canvasPlot";

describe("canvasPlot scale & spectrum helpers", () => {
  it("pads Y ranges smoothly while keeping soft-zero anchors", () => {
    const [lo, hi] = niceRange(2, 100, 0.08);
    expect(lo).toBe(0);
    expect(hi).toBeCloseTo(107.84, 2);

    const [flatLo, flatHi] = niceRange(5, 5);
    expect(flatLo).toBeLessThan(5);
    expect(flatHi).toBeGreaterThan(5);
  });

  it("generates human-readable linear and logarithmic ticks", () => {
    const ticks = niceTicks(0, 100, 5);
    expect(ticks).toEqual([0, 20, 40, 60, 80, 100]);

    const logTicks = logFreqTicks(10, 1000);
    expect(logTicks).toEqual([10, 20, 50, 100, 200, 500, 1000]);
  });

  it("converts amplitudes to dB with floor clamping and formats frequency labels", () => {
    expect(ampToDb(1)).toBeCloseTo(0, 5);
    expect(ampToDb(0.1)).toBeCloseTo(-20, 5);
    expect(ampToDb(0, -120)).toBe(-120);

    expect(formatFreqLabel(0)).toBe("0");
    expect(formatFreqLabel(50)).toBe("50");
    expect(formatFreqLabel(2500)).toBe("2.5k");
    expect(formatFreqLabel(1_250_000)).toBe("1.25M");
  });
});
