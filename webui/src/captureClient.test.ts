import { expect, it, vi } from "vitest";
import channelFixture from "../../crates/rtt/tests/fixtures/channels.json";
import {
  admitPlan,
  appendSignals,
  applyPlan,
  applyRttPlots,
  clearPlan,
  expandExpr,
  pausePlan,
  ramCaptureSignals,
  splitPresetSignals,
  startRun,
  stopRun,
} from "./captureClient";
import { isActiveRttUpChannel, type PresetSignal, type SeriesInfo } from "./protocol";
import { draftSignals } from "./timeline/planDraft";

const ram: SeriesInfo = {
  seriesId: 1,
  name: "a",
  root: "root",
  mode: "auto",
  actualMode: "hss",
  rateHz: 500,
  group: "G1",
  color: "#fff",
  error: null,
};
const rtt = [
  { ...ram, seriesId: 2, name: "requested", mode: "rtt", actualMode: "off" },
  { ...ram, seriesId: 3, name: "actual", actualMode: "rtt" },
];

it("keeps ordered RAM expressions and requested modes, excluding either RTT marker", () => {
  const second = { ...ram, seriesId: 4, name: "b", mode: "poll", group: null, color: null };
  expect(ramCaptureSignals([second, ...rtt, ram])).toEqual([
    { expr: "b", mode: "poll", group: null, color: null },
    { expr: "a", mode: "auto", group: "G1", color: "#fff" },
  ]);
  expect(ramCaptureSignals([])).toEqual([]);
  expect(ramCaptureSignals(undefined)).toEqual([]);
  expect(ramCaptureSignals(null)).toEqual([]);
});

it("selects the same active up channels as the Rust RTT engine", () => {
  const active = channelFixture.channels.filter(isActiveRttUpChannel);
  expect(active.map((ch) => ch.index)).toEqual(channelFixture.activeIndices);
});

it("records RTT-only live data without reviving RAM signals from a stale draft", async () => {
  const planDraft = [ram];
  expect(draftSignals({ series: [], planDraft })).toEqual(ramCaptureSignals(planDraft));
  const signals = draftSignals({ series: rtt, planDraft });
  expect(signals).toEqual([]);
  const call = vi
    .fn()
    .mockResolvedValueOnce({ channels: channelFixture.channels })
    .mockResolvedValueOnce({ status: "admitted", plan: { signals: [] } })
    .mockResolvedValueOnce({ runId: "raw", dir: "/runs/raw" });
  await startRun({ call }, signals, 500);
  expect(call.mock.calls.map(([method]) => method)).toEqual([
    "rtt.channels",
    "plan.admit",
    "run.start",
  ]);
  expect(call.mock.calls[1][1].plan).toMatchObject({
    signals: [],
    rttChannels: [
      { channel: 3, name: " raw ", expectedBytesPerSec: 0 },
      { channel: 0, name: "", expectedBytesPerSec: 0 },
      { channel: 2, name: "log", expectedBytesPerSec: 0 },
    ],
  });
});

it("does not admit or start an RTT-only run without usable up channels", async () => {
  const call = vi.fn().mockResolvedValue({
    channels: [
      { direction: "down", index: 0, name: "input", size: 64 },
      { direction: "up", index: 0, name: "disabled", size: 0 },
    ],
  });
  await expect(startRun({ call }, [], 500)).rejects.toThrow("Select signals");
  expect(call.mock.calls).toEqual([["rtt.channels"]]);
});

it("carries the exact admitted plan into a live Run and reports Poll downgrade", async () => {
  const plan = {
    planDigest: "hash",
    signals: [{ expr: "g", actualRateHz: 100, downgradeReason: "Poll 100 Hz" }],
  };
  const call = vi
    .fn()
    .mockResolvedValueOnce({ status: "admitted", plan })
    .mockResolvedValueOnce({ runId: "first", dir: "/runs/first" });
  const started = await startRun({ call }, [{ expr: "g", mode: "auto" }], 1000, "/ws");
  expect(started.notes).toBe("Poll 100 Hz");
  expect(call.mock.calls[0][0]).toBe("plan.admit");
  expect(call.mock.calls[0][1].plan.signals[0].constraint.allowPollFallback).toBe(true);
  expect(call.mock.calls[1]).toEqual([
    "run.start",
    { attachLive: true, workspace: "/ws", resolvedPlan: plan },
  ]);
  call.mockResolvedValueOnce({
    dir: "/runs/first",
    summary: { totalSamples: 300, sources: [{ recorderDropped: 0 }, { recorderDropped: 2 }] },
  });
  expect(await stopRun({ call }, started.runId)).toEqual({
    path: "/runs/first",
    samples: 300,
    dropped: 2,
  });
  expect(call.mock.calls[2]).toEqual(["run.stop", { runId: "first" }]);
});

it("preserves hard HSS requirements and never starts a rejected plan", async () => {
  const call = vi.fn().mockResolvedValueOnce({
    status: "rejected",
    reasons: [{ code: "hardStreamBudgetExceeded", signal: "iq", reason: "no stream" }],
  });
  await expect(startRun({ call }, [{ expr: "iq", mode: "hss" }], 1000)).rejects.toThrow(
    "iq: hardStreamBudgetExceeded: no stream",
  );
  expect(call).toHaveBeenCalledTimes(1);
  expect(call.mock.calls[0][1].plan.signals[0].constraint.allowPollFallback).toBe(false);
});

it("does not relabel RTT or an off rate as RAM capture", async () => {
  const call = vi.fn();
  await expect(admitPlan({ call }, [{ expr: "g", mode: "rtt" }], 50)).rejects.toThrow("RTT");
  await expect(admitPlan({ call }, [{ expr: "g" }], 0)).rejects.toThrow("non-zero");
  expect(call).not.toHaveBeenCalled();
});

it("requests explicit polling even on hardware with HSS", async () => {
  const call = vi.fn().mockResolvedValue({ status: "admitted", plan: { signals: [] } });
  await admitPlan({ call }, [{ expr: "g", mode: "poll" }], 50);
  expect(call.mock.calls[0][1].pollOnly).toBe(true);
});

it("applies admitted preview plans live with group/color and supports pause/clear", async () => {
  const plan = {
    planDigest: "live-hash",
    signals: [{ expr: "g_hss[0]", actualRateHz: 1000 }],
  };
  const call = vi
    .fn()
    .mockResolvedValueOnce({ status: "admitted", plan })
    .mockResolvedValueOnce({
      series: [{ seriesId: 1, name: "g_hss[0]", actualMode: "hss", rateHz: 1000 }],
      rate: { rateHz: 1000, maxHz: 1000 },
    })
    .mockResolvedValueOnce({ series: [], rate: { rateHz: 0, maxHz: 1000 } })
    .mockResolvedValueOnce({ series: [], rate: { rateHz: 1000, maxHz: 1000 } });
  const applied = await applyPlan(
    { call },
    [{ expr: "g_hss[0]", mode: "auto", group: "Motor", color: "#22c55e" }],
    1000,
  );
  expect(applied.series).toHaveLength(1);
  expect(call.mock.calls[1]).toEqual([
    "plan.apply",
    {
      resolvedPlan: plan,
      signalMeta: [{ expr: "g_hss[0]", group: "Motor", color: "#22c55e" }],
    },
  ]);
  await pausePlan({ call });
  expect(call.mock.calls[2]).toEqual(["plan.apply", { rateHz: 0 }]);
  await clearPlan({ call });
  expect(call.mock.calls[3]).toEqual(["plan.apply", { clear: true }]);
});

it("expands aggregate expressions to scalar leaves and falls back on error", async () => {
  const call = vi
    .fn()
    .mockResolvedValueOnce({ leaves: [{ expr: "g_pid.kp" }, { expr: "g_pid.ki" }] })
    .mockRejectedValueOnce(new Error("no elf"));
  expect(await expandExpr({ call }, "g_pid")).toEqual(["g_pid.kp", "g_pid.ki"]);
  expect(await expandExpr({ call }, "missing")).toEqual(["missing"]);
});

it("merges existing live series when appending signals in preview mode", async () => {
  const plan = {
    planDigest: "merged",
    signals: [
      { expr: "a", actualRateHz: 500 },
      { expr: "b", actualRateHz: 500 },
    ],
  };
  const call = vi.fn(async (method: string, _params?: object) => {
    switch (method) {
      case "symbols.inspect":
        return { leaves: [{ expr: "b" }] };
      case "timeline.list":
        return { series: [...rtt, ram] };
      case "timeline.rate":
        return { rateHz: 500, maxHz: 1000 };
      case "plan.admit":
        return { status: "admitted", plan };
      case "plan.apply":
        return { series: [], rate: { rateHz: 500, maxHz: 1000 } };
      default:
        throw new Error(method);
    }
  });
  const res = await appendSignals({ call: call as <T>(m: string, p?: object) => Promise<T> }, [
    "b",
  ]);
  expect(res.exprs).toEqual(["b"]);
  expect(call.mock.calls.map(([method]) => method)).toEqual([
    "symbols.inspect",
    "timeline.list",
    "timeline.rate",
    "plan.admit",
    "plan.apply",
  ]);
  expect(call.mock.calls[3][1]).toMatchObject({
    plan: {
      signals: [
        { expr: "a", rateHz: 500 },
        { expr: "b", rateHz: 500 },
      ],
    },
  });
  expect(call.mock.calls[4][1]).toEqual({
    resolvedPlan: plan,
    signalMeta: [{ expr: "a", group: "G1", color: "#fff" }],
  });
});

const presetSignal: PresetSignal = {
  kind: "expr",
  expr: "a",
  mode: "hss",
  group: "G",
  color: "#abc",
  hidden: true,
};

it("splits conflicting preset markers without mutating the source or reordering either group", () => {
  const byKind = Object.freeze({ ...presetSignal, kind: "rtt" as const, expr: "log" });
  const byMode = Object.freeze({ ...presetSignal, mode: "rtt", expr: "temp", color: null });
  const second = { ...presetSignal, expr: "b", mode: "auto", group: null };
  const result = splitPresetSignals([byKind, presetSignal, byMode, second]);
  expect(result.ram).toEqual([presetSignal, second]);
  expect(result.rtt).toEqual([
    { ...byKind, mode: "rtt" },
    { ...byMode, kind: "rtt" },
  ]);
  expect(splitPresetSignals([])).toEqual({ ram: [], rtt: [] });
});

it("only removes stale RTT plots on replacement and preserves plot metadata", async () => {
  const { ram, rtt } = splitPresetSignals([{ ...presetSignal, kind: "rtt" }]);
  expect(ram).toEqual([]);
  const call = vi.fn().mockResolvedValueOnce({
    signals: [
      { name: "a", seriesId: 1 },
      { name: "old", seriesId: 0 },
      { name: "unused", seriesId: null },
    ],
  });
  const plot = ["rtt.plot", { rttSignal: "a", group: "G", color: "#abc" }];
  await applyRttPlots({ call }, rtt, true);
  expect(call.mock.calls).toEqual([["rtt.signals"], ["rtt.unplot", { seriesId: 0 }], plot]);
  call.mockClear();
  await applyRttPlots({ call }, rtt, false);
  expect(call.mock.calls).toEqual([plot]);
});
