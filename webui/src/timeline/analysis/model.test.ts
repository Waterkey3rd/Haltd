import { expect, it, vi } from "vitest";
import { analyze, anchor } from "./model";

it("never loses nanoseconds when selecting an explicit anchor", () => {
  const data = {
    anchor: "explicitTimestamp",
    leftTNs: "1798438146041784007",
    rightTNs: "1798438146041784008",
    rationale: "trigger",
  };
  expect(anchor(data)).toMatchObject({ leftTNs: data.leftTNs, rightTNs: data.rightTNs });
  expect(() => anchor({ ...data, rationale: " " })).toThrow("rationale");
});
it("requires a named threshold crossing or an explicit shared boundary", () => {
  expect(
    anchor({ anchor: "thresholdCrossing", signal: "iq", threshold: "0", edge: "rising" }),
  ).toMatchObject({ signal: "iq", threshold: 0, rising: true });
  expect(anchor({ anchor: "boundary", boundary: "stop" })).toEqual({
    kind: "boundary",
    boundary: "stop",
  });
  expect(() => anchor({ anchor: "thresholdCrossing", threshold: "1" })).toThrow("signal");
});
it("executes only offline RPCs; sends the exact alignment and diff settings", async () => {
  const call = vi.fn();
  await analyze(
    { call },
    {
      runDir: "A",
      decoder: "can_frame_decoder",
      config: '{"channel":2}',
      alignSignal: "iq",
      decodedWaveform: "can.torque_nm",
      threshold: "10",
      toleranceMs: "2",
      recompute: "on",
    },
  );
  await analyze(
    { call },
    {
      runDir: "A",
      mode: "diff",
      rightRunDir: "B",
      anchor: "faultCard",
      exception: "3",
      toleranceMs: "0.5",
      signals: "iq, v",
    },
  );
  expect(call.mock.calls).toEqual([
    [
      "preview.analyze.operator",
      {
        runDir: "A",
        builtin: "can_frame_decoder",
        config: { channel: 2 },
        alignSignal: "iq",
        decodedWaveform: "can.torque_nm",
        threshold: 10,
        toleranceNs: 2000000,
        recompute: true,
      },
    ],
    [
      "preview.analyze.diff",
      {
        leftRunDir: "A",
        rightRunDir: "B",
        request: {
          anchor: { kind: "faultCard", exception: 3 },
          toleranceNs: 500000,
          signals: ["iq", "v"],
        },
      },
    ],
  ]);
});
