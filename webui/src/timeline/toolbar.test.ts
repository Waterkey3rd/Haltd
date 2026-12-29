import { describe, expect, it } from "vitest";
import { canFollowLiveTarget } from "./queryController";
import { buildRateOptions, formatRateHz, formatRecordLabel } from "./toolbar";

describe("timeline rate options", () => {
  it("formats Hz and kHz labels concisely", () => {
    expect(formatRateHz(0)).toBe("Off");
    expect(formatRateHz(500)).toBe("500 Hz");
    expect(formatRateHz(1000)).toBe("1 kHz");
    expect(formatRateHz(2500)).toBe("2.5 kHz");
    expect(formatRateHz(6250)).toBe("6.25 kHz");
    expect(formatRateHz(100_000)).toBe("100 kHz");
  });

  it("scales rate presets to probe maxHz (probe-rs, J-Link, XR-DAP)", () => {
    const probers = buildRateOptions(100, 50).map((o) => o.value);
    expect(probers).toEqual([0, 100, 50, 20, 10]);

    const jlink = buildRateOptions(1000, 1000).map((o) => o.value);
    expect(jlink).toEqual([0, 1000, 500, 200, 100, 50, 20, 10]);

    const xrdap = buildRateOptions(100_000, 6250);
    expect(xrdap[0]).toEqual({ value: 0, label: "Off" });
    expect(xrdap[1]).toEqual({ value: 100_000, label: "100 kHz" });
    expect(xrdap.some((o) => o.value === 6250 && o.label === "6.25 kHz")).toBe(true);
    expect(xrdap.some((o) => o.value === 2500 && o.label === "2.5 kHz")).toBe(true);
  });

  it("preserves custom active rates in descending order", () => {
    const opts = buildRateOptions(100_000, 3333).map((o) => o.value);
    expect(opts[0]).toBe(0);
    expect(opts).toContain(3333);
    const nonZero = opts.slice(1);
    expect(nonZero).toEqual([...nonZero].sort((a, b) => b - a));
  });

  it("formats fixed-width mm:ss recording label without sample-count width jitter", () => {
    expect(formatRecordLabel(0)).toBe("00:00");
    expect(formatRecordLabel(75.9)).toBe("01:15");
  });

  it("stops live timeline scrolling when disconnected, rate is Off, halted, or in playback", () => {
    const base = {
      lastConnectedTarget: true,
      sampleRateHz: 1000,
      halts: [] as Array<{ from: number; to: number | null }>,
      tracks: [{} as never],
      series: [{ actualMode: "hss" } as never],
    };
    for (const actualMode of ["external", "derived"]) {
      const disconnected = { ...base, lastConnectedTarget: false, sampleRateHz: 0 };
      expect(
        canFollowLiveTarget({ ...disconnected, series: [{ seriesId: 2, actualMode } as never] }),
      ).toBe(true);
      expect(
        canFollowLiveTarget({
          ...disconnected,
          series: [{ seriesId: -1000, actualMode } as never],
        }),
      ).toBe(false);
    }
    expect(canFollowLiveTarget(base)).toBe(true);
    expect(canFollowLiveTarget({ ...base, lastConnectedTarget: false })).toBe(false);
    expect(canFollowLiveTarget({ ...base, sampleRateHz: 0 })).toBe(false);
    expect(canFollowLiveTarget({ ...base, halts: [{ from: 2.5, to: null }] })).toBe(false);
    expect(canFollowLiveTarget({ ...base, halts: [{ from: 2.5, to: 4.0 }] })).toBe(true);
    expect(canFollowLiveTarget({ ...base, series: [{ actualMode: "playback" } as never] })).toBe(
      false,
    );
  });
});
