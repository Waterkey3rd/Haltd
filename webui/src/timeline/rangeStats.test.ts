import { describe, expect, it } from "vitest";
import { clampCapsulePosition, computeLocalRangeStats } from "./rangeStats";
import { createTestState } from "./state.fixture";

describe("rangeStats local computation & capsule positioning", () => {
  it("computes min/max/mean/rms/p2p from StreamBuffer ignoring NaN", () => {
    const state = createTestState();
    state.streamBuffer.mountTrace(
      1,
      Float64Array.of(0.0, 0.5, 1.0, 1.5, 2.0, 3.0),
      Float64Array.of(10, -2, Number.NaN, 2, 4, 99),
    );
    const stats = computeLocalRangeStats(state, 1, 0.5, 2.0);
    expect(stats).not.toBeNull();
    expect(stats!.count).toBe(3);
    expect(stats!.min).toBe(-2);
    expect(stats!.max).toBe(4);
    expect(stats!.p2p).toBe(6);
    expect(stats!.mean).toBeCloseTo((4 - 2 + 2) / 3, 6);
    expect(stats!.rms).toBeCloseTo(Math.sqrt((4 + 4 + 16) / 3), 6);
  });

  it("falls back to lastColumns when StreamBuffer has no samples in range", () => {
    const state = createTestState();
    state.lastColumns = {
      xs: Float64Array.of(1, 2, 3, 4),
      result: {
        revision: 1,
        t0: 1e9,
        t1: 4e9,
        columns: 4,
        series: new Map([
          [
            7,
            {
              min: Float64Array.of(0, -5, 1, 10),
              max: Float64Array.of(0, 5, 3, 10),
            },
          ],
        ]),
      },
    };
    const stats = computeLocalRangeStats(state, 7, 1.5, 3.5);
    expect(stats).not.toBeNull();
    expect(stats!.count).toBe(2);
    expect(stats!.min).toBe(-5);
    expect(stats!.max).toBe(5);
    expect(stats!.p2p).toBe(10);
  });

  it("clamps floating capsule inside narrow workspace bounds", () => {
    const leftEdge = clampCapsulePosition(20, 40, 340, 64, 520, 360);
    expect(leftEdge.left).toBe(8);
    expect(leftEdge.top).toBe(52); // flipped below anchor because 40 - 64 - 10 < 8

    const rightEdge = clampCapsulePosition(510, 200, 340, 64, 520, 360);
    expect(rightEdge.left).toBe(172); // 520 - 340 - 8
    expect(rightEdge.top).toBe(126); // 200 - 64 - 10
  });
});
