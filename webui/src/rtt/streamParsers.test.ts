import { describe, expect, it } from "vitest";
import {
  findLiveOperatorForChannel,
  formatDerivedRowAsLogLine,
  formatHexPreview,
  isByteStreamOperator,
  type PluginSummaryInfo,
} from "./streamParsers";

function makePlugin(overrides: Partial<PluginSummaryInfo> = {}): PluginSummaryInfo {
  return {
    id: "com.example.op",
    name: "Example",
    version: "0.1.0",
    role: "operator",
    archs: ["any"],
    description: "",
    origin: "user",
    dir: "/tmp/op",
    trustDigest: "abc",
    trusted: true,
    enabled: false,
    inputs: [{ kind: "byteStream", channel: null }],
    runState: { state: "stopped" },
    liveOperator: null,
    uiTitle: null,
    uiUrl: null,
    uiSlot: null,
    ...overrides,
  };
}

describe("streamParsers helpers", () => {
  it("identifies byte-stream compatible operator plugins", () => {
    expect(isByteStreamOperator(makePlugin())).toBe(true);
    expect(isByteStreamOperator(makePlugin({ inputs: [{ kind: "rawRtt", channel: 0 }] }))).toBe(
      true,
    );
    expect(
      isByteStreamOperator(makePlugin({ inputs: [{ kind: "scalarTrack", name: "iq" }] })),
    ).toBe(false);
    expect(isByteStreamOperator(makePlugin({ role: "source" }))).toBe(false);
  });

  it("finds active live operator attached to a channel", () => {
    const ops = [
      {
        operatorId: "p@ch100",
        pluginId: "p",
        channel: 100,
        running: true,
        batchesProcessed: 2,
        subscriberSkipped: 0,
        derivedSeriesIds: [],
        lastError: null,
      },
    ];
    expect(findLiveOperatorForChannel(ops, 100)?.operatorId).toBe("p@ch100");
    expect(findLiveOperatorForChannel(ops, 0)).toBeNull();
  });

  it("formats structured log rows and arbitrary protocol tables cleanly", () => {
    expect(
      formatDerivedRowAsLogLine(
        {
          tNs: 1000,
          cells: {
            level: "error",
            target: "motor",
            message: "overcurrent",
            location: "foc.rs:42",
            iq: 18.5,
          },
        },
        ["level", "target", "message", "location", "iq"],
      ),
    ).toBe("[E] [motor] overcurrent (foc.rs:42) iq=18.5");

    expect(
      formatDerivedRowAsLogLine({ tNs: 2000, cells: { frameId: 256, torque: 3.5 } }, [
        "frameId",
        "torque",
      ]),
    ).toBe("frameId=256 torque=3.5");
  });

  it("formats binary chunks into readable hex + ASCII preview lines", () => {
    const out = formatHexPreview(new Uint8Array([0xaa, 0x55, 0x41, 0x42]), 16, 4);
    expect(out).toBe("000010: aa 55 41 42  |.UAB|\n");
  });
});
