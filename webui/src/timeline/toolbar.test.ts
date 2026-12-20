import { describe, expect, it } from "vitest";
import { buildRateOptions, formatRateHz } from "./toolbar";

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
});
