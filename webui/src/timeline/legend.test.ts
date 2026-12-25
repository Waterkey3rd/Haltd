import { describe, expect, it } from "vitest";
import type { SeriesInfo } from "../client";
import { describeModeBadge } from "./legend";

function makeSeries(overrides: Partial<SeriesInfo>): SeriesInfo {
  return {
    seriesId: 1,
    name: "g_speed",
    root: "g_speed",
    mode: "auto",
    actualMode: "hss",
    rateHz: 1000,
    error: null,
    group: null,
    color: null,
    ...overrides,
  };
}

describe("describeModeBadge", () => {
  it("formats J-Link HSS badges with compact kHz suffix", () => {
    expect(describeModeBadge(makeSeries({ actualMode: "hss", rateHz: 1000 }))).toEqual({
      label: "HSS 1k",
      title: "Source: HSS @ 1000 Hz",
      modeCls: "hss",
    });
  });

  it("maps probe-timed series to HW label and hss styling class", () => {
    expect(describeModeBadge(makeSeries({ actualMode: "probe-timed", rateHz: 2000 }))).toEqual({
      label: "HW 2k",
      title: "Source: HW @ 2000 Hz",
      modeCls: "hss",
    });
    expect(describeModeBadge(makeSeries({ actualMode: "probe-timed", rateHz: 0 }))).toEqual({
      label: "HW",
      title: "Source: HW",
      modeCls: "hss",
    });
  });

  it("preserves poll and error badges", () => {
    expect(describeModeBadge(makeSeries({ actualMode: "poll", rateHz: 50 }))).toEqual({
      label: "POLL 50",
      title: "Source: POLL @ 50 Hz",
      modeCls: "poll",
    });
    expect(describeModeBadge(makeSeries({ actualMode: "none", error: "not supported" }))).toEqual({
      label: "ERR",
      title: "not supported",
      modeCls: "err",
    });
    expect(describeModeBadge(makeSeries({ actualMode: "none", rateHz: 0, error: null }))).toEqual({
      label: "OFFLINE",
      title: "Queued offline — will bind when debugging starts",
      modeCls: "off",
    });
    expect(
      describeModeBadge(
        makeSeries({ actualMode: "none", rateHz: 0, error: "no target is connected" }),
      ),
    ).toEqual({
      label: "OFFLINE",
      title: "Queued offline — will bind when debugging starts",
      modeCls: "off",
    });
  });
});
