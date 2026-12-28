import { expect, it, vi } from "vitest";
import { admitPreviewPlan, startPreviewRun, stopPreviewRun } from "./previewCapture";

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
  const call = vi
    .fn()
    .mockResolvedValueOnce({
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
