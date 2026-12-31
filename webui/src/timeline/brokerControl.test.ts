import { afterEach, expect, it, vi } from "vitest";
import { operator } from "../operator";
import { type BrokerStatus, readDaemonChannel } from "../protocol";
import { controlResult, requestControl } from "./brokerControl";

const status: BrokerStatus = {
  sessionId: "session_1",
  generation: 2,
  owner: { id: "dap-session", role: "dap" },
  phaseDetail: { kind: "idle" },
  pendingApprovals: [],
  syncNotifications: [],
};

afterEach(() => {
  operator.value = null;
  vi.unstubAllGlobals();
});

it("reads identity rather than guessing from the endpoint, rejects unrelated services", async () => {
  const fetch = vi
    .fn()
    .mockResolvedValueOnce({
      ok: true,
      json: async () => ({ product: "haltd", channel: "v2", protocolVersion: 2 }),
    })
    .mockResolvedValueOnce({
      ok: true,
      json: async () => ({ product: "unknown", channel: "stable" }),
    });
  vi.stubGlobal("fetch", fetch);
  expect(await readDaemonChannel("/api/identity")).toBe("v2");
  await expect(readDaemonChannel("/api/identity")).rejects.toThrow("identity");
});

it.each(["halt", "go", "reset"] as const)(
  "rejects %s before identity verification",
  async (intent) => {
    const call = vi.fn();
    await expect(requestControl({ channel: undefined, call }, intent)).rejects.toThrow();
    expect(call).not.toHaveBeenCalled();
  },
);

it("never self-approves or replays a preview control across generations", async () => {
  const call = vi
    .fn()
    .mockResolvedValueOnce(status)
    .mockResolvedValueOnce({ outcome: { kind: "pending_approval", approvalId: 11 } });
  const pending = await requestControl({ channel: "v2", call }, "reset");
  expect(call.mock.calls).toEqual([
    ["broker.status"],
    [
      "control.request",
      {
        sessionId: status.sessionId,
        generation: 2,
        _clientRole: "webui",
        _clientId: "timeline",
        intent: "reset",
        halt: false,
      },
    ],
  ]);
  expect(pending).toBeDefined();
  if (!pending) throw new Error("no pending request");
  const confirmed = { ...status, syncNotifications: [{ approvalId: 11 }] };
  expect(controlResult(confirmed, pending)).toBe("executed");
  expect(controlResult({ ...confirmed, generation: 3 }, pending)).toBe("closed");
  expect(controlResult(status, pending)).toBe("closed");
  expect(
    controlResult(
      {
        ...status,
        pendingApprovals: [
          { approvalId: 11, requester: { role: "webui", id: "timeline" }, intent: "reset_run" },
        ],
      },
      pending,
    ),
  ).toBe("pending");
});

it("blocks recovery and shows the reason without issuing a target request", async () => {
  const call = vi.fn().mockResolvedValue({
    ...status,
    phaseDetail: { kind: "recovery_required", reason: "probe lost", flashBlocked: true },
  });
  await expect(requestControl({ channel: "v2", call }, "go")).rejects.toThrow("probe lost");
  expect(call).toHaveBeenCalledTimes(1);
});

it("busy is a final outcome, not a retry or a stable fallback", async () => {
  const call = vi
    .fn()
    .mockResolvedValueOnce(status)
    .mockResolvedValueOnce({ outcome: { kind: "busy", queued: false } });
  await expect(requestControl({ channel: "v2", call }, "halt")).rejects.toThrow("busy");
  expect(call).toHaveBeenCalledTimes(2);
});

it("executes once on the paired connection and rejects a stale binding", async () => {
  operator.value = {
    sessionId: status.sessionId,
    generation: 2,
    firmwareDigest: "A",
  };
  const call = vi
    .fn()
    .mockResolvedValueOnce({ ...status, target: { firmwareDigest: "A" } })
    .mockResolvedValueOnce({ outcome: { kind: "control_executed" } })
    .mockResolvedValueOnce({ ...status, target: { firmwareDigest: "B" } });
  await requestControl({ channel: "v2", call }, "go");
  expect(call.mock.calls[1]).toEqual([
    "control.execute",
    expect.objectContaining({ ...operator.value, intent: "go" }),
  ]);
  await expect(requestControl({ channel: "v2", call }, "halt")).rejects.toThrow("changed");
  expect(call).toHaveBeenCalledTimes(3);
  expect(operator.value).toBeNull();
});
