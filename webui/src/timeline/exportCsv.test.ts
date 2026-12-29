import { describe, expect, it } from "vitest";
import {
  buildExportCsvUrl,
  defaultExportFilename,
  defaultExportRangeMode,
  resolveTimeBoundsNs,
} from "./exportCsv";
import { createTestState } from "./state.fixture";

describe("timeline exportCsv helpers", () => {
  it("chooses cursor range when both cursors are set, otherwise visible window", () => {
    const state = createTestState();
    expect(defaultExportRangeMode(state)).toBe("visible");

    state.cursorA = 1.5;
    expect(defaultExportRangeMode(state)).toBe("visible");

    state.cursorB = 0.75;
    expect(defaultExportRangeMode(state)).toBe("cursors");
  });

  it("computes integer nanosecond bounds for cursors, visible window, and full history", () => {
    const state = createTestState();
    state.division = 0.5; // 5s span
    state.followLive = false;
    state.viewEnd = 12.0;
    state.cursorA = 4.2;
    state.cursorB = 2.0;

    expect(resolveTimeBoundsNs("cursors", state, 20)).toEqual({
      t0: 2_000_000_000,
      t1: 4_200_000_000,
    });
    expect(resolveTimeBoundsNs("visible", state, 20)).toEqual({
      t0: 7_000_000_000,
      t1: 12_000_000_000,
    });

    state.followLive = true;
    expect(resolveTimeBoundsNs("visible", state, 20)).toEqual({
      t0: 15_000_000_000,
      t1: 20_000_000_000,
    });

    expect(resolveTimeBoundsNs("all", state, 20)).toEqual({});
  });

  it("builds semantic export filenames and URLs", () => {
    const fixedDate = new Date(2026, 3, 5, 9, 8, 7); // 20260405_090807
    expect(defaultExportFilename("FOC: Current / Loop", "csv", fixedDate)).toBe(
      "FOC_Current_Loop_20260405_090807.csv",
    );
    expect(defaultExportFilename(null, "png", fixedDate)).toBe("timeline_20260405_090807.png");

    const url = buildExportCsvUrl(
      {
        seriesIds: [1, 3],
        t0: 1000,
        t1: 2000,
        zoh: true,
        relativeTime: true,
        runDir: "/tmp/run_1",
      },
      "foc.csv",
    );
    expect(url).toContain("/api/export.csv?");
    expect(url).toContain("seriesIds=1%2C3");
    expect(url).toContain("zoh=true");
    expect(url).toContain("runDir=%2Ftmp%2Frun_1");
    expect(url).toContain("filename=foc.csv");
  });
});
