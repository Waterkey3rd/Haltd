import { afterEach, expect, it, vi } from "vitest";
import { Client } from "./client";
import { BackendRpcError } from "./shared/rpcError";
import errors from "./shared/rpcErrors.fixture.json";

afterEach(() => vi.unstubAllGlobals());

it("preserves RPC diagnostics without changing Timeline error text", async () => {
  const send = vi.fn();
  const socket = {
    readyState: 1,
    send,
    onopen: async () => {},
    onmessage: (_event: { data: string }) => {},
  };
  vi.stubGlobal(
    "WebSocket",
    Object.assign(
      vi.fn(() => socket),
      { OPEN: 1 },
    ),
  );
  vi.stubGlobal("location", { host: "localhost" });
  vi.stubGlobal("fetch", async () =>
    Response.json({ product: "haltd", channel: "v2", protocolVersion: 2 }),
  );
  const client = new Client();
  client.connect();
  await socket.onopen();
  for (const [key, error] of Object.entries(errors)) {
    const result = client.call("plan.apply");
    const { id } = JSON.parse(send.mock.lastCall?.[0]);
    socket.onmessage({ data: JSON.stringify({ jsonrpc: "2.0", id, error }) });
    const rejected = await result.catch((reason: unknown) => reason);
    expect(rejected).toBeInstanceOf(BackendRpcError);
    expect(String(rejected)).toBe(`Error: ${error.message}`);
    expect(rejected).toMatchObject({
      rpcCode: error.code,
      message: error.message,
      haltd: key === "hss" ? errors.hss.data : undefined,
    });
  }
  expect(send).toHaveBeenCalledTimes(Object.keys(errors).length);
});
