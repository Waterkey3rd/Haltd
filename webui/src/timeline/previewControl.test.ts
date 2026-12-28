import { afterEach, expect, it, vi } from "vitest";
import { type PreviewStatus, readDaemonChannel } from "../protocol";
import { controlResult, requestControl } from "./previewControl";

const status: PreviewStatus = {
  sessionId: "session_1",
  generation: 2,
  owner: { id: "dap-session", role: "dap" },
  phaseDetail: { kind: "idle" },
  pendingApprovals: [],
  syncNotifications: [],
};

afterEach(() => {
  vi.unstubAllGlobals();
});

it("reads identity rather than guessing from the endpoint, rejects unrelated services", async () => {
  const fetch = vi
    .fn()
    .mockResolvedValueOnce({
      ok: true,
      json: async () => ({ product: "haltd", channel: "preview", protocolVersion: 2 }),
    })
    .mockResolvedValueOnce({
      ok: true,
      json: async () => ({ product: "unknown", channel: "stable" }),
    });
  vi.stubGlobal("fetch", fetch);
  expect(await readDaemonChannel("/api/identity")).toBe("preview");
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
  const pending = await requestControl({ channel: "preview", call }, "reset");
  expect(call.mock.calls).toEqual([
    ["preview.status"],
    [
      "preview.control.request",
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
  await expect(requestControl({ channel: "preview", call }, "go")).rejects.toThrow("probe lost");
  expect(call).toHaveBeenCalledTimes(1);
});

it("busy is a final outcome, not a retry or a stable fallback", async () => {
  const call = vi
    .fn()
    .mockResolvedValueOnce(status)
    .mockResolvedValueOnce({ outcome: { kind: "busy", queued: false } });
  await expect(requestControl({ channel: "preview", call }, "halt")).rejects.toThrow("busy");
  expect(call).toHaveBeenCalledTimes(2);
});
