import { describe, expect, it } from "vitest";
import type { BrokerMessageEntry } from "../../protocol";
import {
  formatOutcomeSummary,
  matchesMessageFilter,
  mergeMessages,
  parseTuneBounds,
  pendingCount,
  updateBrokerSnapshot,
} from "./approvalsModel";

const msg = (seq: number, operation: string, kind = "control_executed"): BrokerMessageEntry => ({
  seq,
  requestId: seq,
  requester: { id: "cli-1", role: "cli" },
  sessionId: "session_1",
  generation: 1,
  firmwareDigest: "fw",
  operation,
  reason: "test",
  atNs: seq * 1000,
  outcome: { kind },
});

describe("approvalsModel", () => {
  it("validates tuning bounds with positive ms and TTL", () => {
    expect(parseTuneBounds("0", "2", "250", "30", 0)).toEqual({
      minValue: 0,
      maxValue: 2,
      minIntervalNs: 250_000_000,
      ttlNs: 30_000_000_000,
    });
    expect(parseTuneBounds("1", "2", "30", "60", 0)).toBeUndefined();
    expect(parseTuneBounds("0", "2", "0", "60", 0)).toBeUndefined();
    expect(parseTuneBounds("0", "2", "30", "0", 0)).toBeUndefined();
    expect(parseTuneBounds("0", "2", "30", "Infinity", 0)).toBeUndefined();
    expect(parseTuneBounds("", "2", "10", "1", 0)).toBeUndefined();
  });

  it("tracks pending counts across control, param and tool queues", () => {
    updateBrokerSnapshot({
      sessionId: "session_1",
      generation: 1,
      owner: { id: "dap", role: "dap" },
      phaseDetail: { kind: "idle" },
      pendingApprovals: [{ approvalId: 1, requester: { id: "a", role: "agent" }, intent: "halt" }],
      pendingParams: [
        { ticket: 2, granteeId: "cli", symbol: "kp", value: 1, addr: "0x20000000", sizeBytes: 4 },
      ],
      pendingActions: [
        { ticket: 3, kind: "flash", requester: { id: "cli", role: "cli" }, reason: "flash" },
      ],
      pendingToolApprovals: [],
      syncNotifications: [],
    });
    expect(pendingCount.value).toBe(3);
    updateBrokerSnapshot(null);
    expect(pendingCount.value).toBe(0);
  });

  it("deduplicates, caps and filters message history", () => {
    const merged = mergeMessages(
      [msg(1, "control.request"), msg(2, "param.grant")],
      [msg(2, "param.grant"), msg(3, "tool.decide", "denied")],
      2,
    );
    expect(merged.map((m) => m.seq)).toEqual([2, 3]);
    expect(matchesMessageFilter(merged[0], "param")).toBe(true);
    expect(matchesMessageFilter(merged[1], "denied")).toBe(true);
    expect(matchesMessageFilter(merged[0], "denied")).toBe(false);
    expect(formatOutcomeSummary(merged[1])).toBe("denied (?)");
  });
});
