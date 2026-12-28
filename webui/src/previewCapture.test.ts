import { expect, it, vi } from "vitest";
import {
  admitPreviewPlan,
  appendPreviewSignals,
  applyPreviewPlan,
  clearPreviewPlan,
  expandPreviewExpr,
  pausePreviewPlan,
  startPreviewRun,
  stopPreviewRun,
} from "./previewCapture";

it("carries the exact admitted plan into a live Run and reports Poll downgrade", async () => {
  const plan = {
    planDigest: "hash",
    signals: [{ expr: "g", actualRateHz: 100, downgradeReason: "Poll 100 Hz" }],
  };
  const call = vi
    .fn()
    .mockResolvedValueOnce({ status: "admitted", plan })
    .mockResolvedValueOnce({ runId: "first", dir: "/runs/first" });
  const started = await startPreviewRun({ call }, [{ expr: "g", mode: "auto" }], 1000, "/ws");
  expect(started.notes).toBe("Poll 100 Hz");
  expect(call.mock.calls[0][0]).toBe("preview.plan.admit");
  expect(call.mock.calls[0][1].plan.signals[0].constraint.allowPollFallback).toBe(true);
  expect(call.mock.calls[1]).toEqual([
    "preview.run.start",
    { attachLive: true, workspace: "/ws", resolvedPlan: plan },
  ]);
  call.mockResolvedValueOnce({
    dir: "/runs/first",
    summary: { totalSamples: 300, sources: [{ recorderDropped: 0 }, { recorderDropped: 2 }] },
  });
  expect(await stopPreviewRun({ call }, started.runId)).toEqual({
    path: "/runs/first",
    samples: 300,
    dropped: 2,
  });
  expect(call.mock.calls[2]).toEqual(["preview.run.stop", { runId: "first" }]);
});

it("preserves hard HSS requirements and never starts a rejected plan", async () => {
  const call = vi.fn().mockResolvedValueOnce({
    status: "rejected",
    reasons: [{ code: "hardStreamBudgetExceeded", signal: "iq", reason: "no stream" }],
  });
  await expect(startPreviewRun({ call }, [{ expr: "iq", mode: "hss" }], 1000)).rejects.toThrow(
    "iq: hardStreamBudgetExceeded: no stream",
  );
  expect(call).toHaveBeenCalledTimes(1);
  expect(call.mock.calls[0][1].plan.signals[0].constraint.allowPollFallback).toBe(false);
});

it("does not relabel RTT or an off rate as RAM capture", async () => {
  const call = vi.fn();
  await expect(admitPreviewPlan({ call }, [{ expr: "g", mode: "rtt" }], 50)).rejects.toThrow("RTT");
  await expect(admitPreviewPlan({ call }, [{ expr: "g" }], 0)).rejects.toThrow("non-zero");
  expect(call).not.toHaveBeenCalled();
});

it("requests explicit polling even on hardware with HSS", async () => {
  const call = vi.fn().mockResolvedValue({ status: "admitted", plan: { signals: [] } });
  await admitPreviewPlan({ call }, [{ expr: "g", mode: "poll" }], 50);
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
  const applied = await applyPreviewPlan(
    { call },
    [{ expr: "g_hss[0]", mode: "auto", group: "Motor", color: "#22c55e" }],
    1000,
  );
  expect(applied.series).toHaveLength(1);
  expect(call.mock.calls[1]).toEqual([
    "preview.plan.apply",
    {
      resolvedPlan: plan,
      signalMeta: [{ expr: "g_hss[0]", group: "Motor", color: "#22c55e" }],
    },
  ]);
  await pausePreviewPlan({ call });
  expect(call.mock.calls[2]).toEqual(["preview.plan.apply", { rateHz: 0 }]);
  await clearPreviewPlan({ call });
  expect(call.mock.calls[3]).toEqual(["preview.plan.apply", { clear: true }]);
});

it("expands aggregate expressions to scalar leaves and falls back on error", async () => {
  const call = vi
    .fn()
    .mockResolvedValueOnce({ leaves: [{ expr: "g_pid.kp" }, { expr: "g_pid.ki" }] })
    .mockRejectedValueOnce(new Error("no elf"));
  expect(await expandPreviewExpr({ call }, "g_pid")).toEqual(["g_pid.kp", "g_pid.ki"]);
  expect(await expandPreviewExpr({ call }, "missing")).toEqual(["missing"]);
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
        return {
          series: [
            { seriesId: 1, name: "a", mode: "auto", actualMode: "hss", group: "G1", color: "#fff" },
          ],
        };
      case "timeline.rate":
        return { rateHz: 500, maxHz: 1000 };
      case "preview.plan.admit":
        return { status: "admitted", plan };
      case "preview.plan.apply":
        return { series: [], rate: { rateHz: 500, maxHz: 1000 } };
      default:
        throw new Error(method);
    }
  });
  const res = await appendPreviewSignals(
    { call: call as <T>(m: string, p?: object) => Promise<T> },
    ["b"],
  );
  expect(res.exprs).toEqual(["b"]);
  const applyCall = call.mock.calls.find(([m]) => m === "preview.plan.apply");
  expect(applyCall?.[1]).toEqual({
    resolvedPlan: plan,
    signalMeta: [{ expr: "a", group: "G1", color: "#fff" }],
  });
});
