import { expect, it, vi } from "vitest";
import {
  cancelToolSweep,
  decideToolSweep,
  finishToolSweep,
  parseSweepDraft,
  requestToolSweep,
  resolveFixedRamScalar,
  stepToolSweep,
} from "./model";

it("rejects raw hex addresses and out-of-range safe restore values", () => {
  expect(() =>
    parseSweepDraft({
      symbol: "0x20000010",
      minValue: "0",
      maxValue: "10",
      maxSteps: "3",
      minIntervalMs: "10",
      ttlSec: "20",
    }),
  ).toThrow(/raw hex/i);

  expect(() =>
    parseSweepDraft({
      symbol: "g_pid.kp",
      minValue: "1",
      maxValue: "2",
      maxSteps: "3",
      minIntervalMs: "10",
      ttlSec: "20",
      safeRestoreValue: "5",
    }),
  ).toThrow(/safeRestoreValue/);
});

it("rejects non-aligned, bitfield, or stale-digest symbols during resolution", async () => {
  const baseStatus = {
    sessionId: "session_1",
    generation: 2,
    phaseDetail: { kind: "idle" },
    target: { device: "STM32F103C8", firmwareDigest: "fw-a" },
    pendingApprovals: [],
    syncNotifications: [],
  };
  const call = vi
    .fn()
    .mockResolvedValueOnce(baseStatus)
    .mockResolvedValueOnce({
      firmwareDigest: "fw-stale",
      node: {
        expr: "g_pid.kp",
        rawAddress: 0x20000010,
        size: 4,
        scalarKind: "float",
        bitRange: null,
      },
    })
    .mockResolvedValueOnce(baseStatus)
    .mockResolvedValueOnce({
      firmwareDigest: "fw-a",
      node: {
        expr: "flags.en",
        rawAddress: 0x20000010,
        size: 4,
        scalarKind: "float",
        bitRange: "0..1",
      },
    });

  await expect(resolveFixedRamScalar({ call }, "g_pid.kp")).rejects.toThrow(/Stale/);
  await expect(resolveFixedRamScalar({ call }, "flags.en")).rejects.toThrow(/aligned fixed/);
});

it("executes request -> approve -> step -> out-of-band cancel -> safe restore finish", async () => {
  const call = vi
    .fn()
    .mockResolvedValueOnce({
      requestId: 1,
      sessionId: "s1",
      generation: 1,
      nextStep: "Approve",
      outcome: { kind: "pending_approval", approvalId: 9 },
    })
    .mockResolvedValueOnce({
      requestId: 2,
      sessionId: "s1",
      generation: 1,
      nextStep: "Step",
      outcome: { kind: "transaction_started", opSequence: 42 },
    })
    .mockResolvedValueOnce({
      requestId: 3,
      sessionId: "s1",
      generation: 1,
      nextStep: "Continue",
      outcome: { kind: "step_committed", opSequence: 42, stepIndex: 1, value: 2.25 },
    })
    .mockResolvedValueOnce({
      requestId: 4,
      sessionId: "s1",
      generation: 1,
      nextStep: "Finish",
      outcome: {
        kind: "cancelled",
        opSequence: 42,
        stepsExecuted: 1,
        alreadyStartedActionsNotUndone: true,
      },
    })
    .mockResolvedValueOnce({
      requestId: 5,
      sessionId: "s1",
      generation: 1,
      nextStep: "Done",
      outcome: { kind: "transaction_finished", opSequence: 42, restoredSafeValue: 1.5 },
    });

  const target = {
    symbol: "g_pid.kp",
    addr: "0x200000b4",
    sizeBytes: 4 as const,
    typeName: "f32" as const,
    sessionId: "s1",
    generation: 1,
    device: "STM32F103C8",
    firmwareDigest: "fw1",
  };
  const draft = parseSweepDraft({
    symbol: "g_pid.kp",
    minValue: "0.5",
    maxValue: "5.0",
    maxSteps: "4",
    minIntervalMs: "50",
    ttlSec: "30",
    safeRestoreValue: "1.5",
  });

  const req = await requestToolSweep({ call }, target, draft);
  expect(req.outcome.approvalId).toBe(9);
  const dec = await decideToolSweep({ call }, 9, true);
  expect(dec.outcome.opSequence).toBe(42);
  const step = await stepToolSweep({ call }, target, 42, 2.25);
  expect(step.outcome.kind).toBe("step_committed");
  const cancel = await cancelToolSweep({ call }, target, 42);
  expect(cancel.outcome.alreadyStartedActionsNotUndone).toBe(true);
  const fin = await finishToolSweep({ call }, target, 42, true);
  expect(fin.outcome.restoredSafeValue).toBe(1.5);
  expect(call.mock.calls.map(([m]) => m)).toEqual([
    "preview.tool.request",
    "preview.tool.decide",
    "preview.tool.step",
    "preview.tool.cancel",
    "preview.tool.finish",
  ]);
});
