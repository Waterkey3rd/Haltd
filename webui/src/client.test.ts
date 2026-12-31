import { afterEach, expect, it, vi } from "vitest";
import { Client } from "./client";
import { BackendRpcError } from "./shared/rpcError";
import errors from "./shared/rpcErrors.fixture.json";
import { type PendingRpc, sendRpcRequest, settleRpcResponse } from "./shared/rpcResponse";

afterEach(() => vi.unstubAllGlobals());

async function connectClient() {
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
  const reply = (message: object) =>
    socket.onmessage({ data: JSON.stringify({ jsonrpc: "2.0", ...message }) });
  const pushBinary = (buf: ArrayBuffer) =>
    (socket.onmessage as (ev: { data: string | ArrayBuffer }) => void)({ data: buf });
  const lastId = (): number => JSON.parse(send.mock.lastCall?.[0]).id;
  return { client, send, reply, pushBinary, lastId };
}

it("preserves RPC diagnostics without changing Timeline error text", async () => {
  const { client, send, reply, lastId } = await connectClient();
  for (const [key, error] of Object.entries(errors)) {
    const result = client.call("plan.apply");
    reply({ id: lastId(), error });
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

it("matches replies in reverse order without consuming requests on other messages", async () => {
  const { client, send, reply, lastId } = await connectClient();
  const disconnected = vi.fn();
  client.onDisconnected = disconnected;
  const first = client.call("a");
  const a = lastId();
  const second = client.call("b");
  const b = lastId();

  reply({ method: "session.disconnected", params: { reason: "detached" } });
  reply({ method: "other", id: a, params: {} });
  reply({ id: null, result: 1 });
  reply({ id: String(a), result: 2 });
  reply({ id: b + 1, result: 3 });
  reply({ id: b, result: false });
  reply({ id: b, error: errors.hss });
  reply({ id: a, result: 0 });
  await expect(Promise.all([first, second])).resolves.toEqual([0, false]);
  expect(disconnected).toHaveBeenCalledWith({ reason: "detached" });
  expect(send).toHaveBeenCalledTimes(2);
});

it("removes a pending id before either callback and ignores duplicate responses", () => {
  const request = { resolve: vi.fn(), reject: vi.fn() };
  const pending = new Map([
    [0, request],
    [1, request],
  ]);
  request.resolve.mockImplementation(() => expect(pending.has(0)).toBe(false));
  request.reject.mockImplementation(() => expect(pending.has(1)).toBe(false));
  for (let i = 0; i < 2; i++) {
    settleRpcResponse(pending, { id: 0, result: null }, "Error");
    settleRpcResponse(pending, { id: 1, error: errors.hss }, "BackendRpcError");
  }
  expect(request.resolve).toHaveBeenCalledTimes(1);
  expect(request.resolve).toHaveBeenCalledWith(null);
  expect(request.reject).toHaveBeenCalledTimes(1);
  expect(request.reject.mock.calls[0][0].name).toBe("BackendRpcError");
});

it("accepts a response during send and ignores a late duplicate", async () => {
  const { client, send, reply, lastId } = await connectClient();
  send.mockImplementationOnce((raw: string) => {
    const request = JSON.parse(raw);
    expect(request).toEqual({
      jsonrpc: "2.0",
      id: 1,
      method: "timeline.rate",
      params: { rateHz: 0 },
    });
    reply({ id: request.id, result: 0 });
  });
  const result = client.call("timeline.rate", { rateHz: 0 });
  reply({ id: lastId(), result: 99 });
  await expect(result).resolves.toBe(0);
  expect(send).toHaveBeenCalledTimes(1);
});

it("keeps disconnected calls asynchronous and local send failures synchronous", async () => {
  await expect(new Client().call("a")).rejects.toThrow("not connected");
  const { client, send } = await connectClient();
  const failure = new Error("send failed");
  send.mockImplementationOnce(() => {
    throw failure;
  });
  expect(() => client.call("a", { invalid: 1n })).toThrow(TypeError);
  expect(() => client.call("b")).toThrow(failure);
  expect(send).toHaveBeenCalledTimes(1);
});

it("cleans up only the failed request and never retries", () => {
  const pending = new Map<number, PendingRpc>();
  const other = { resolve: vi.fn(), reject: vi.fn() };
  pending.set(1, other);
  const failure = new Error("send failed");
  const send = vi.fn(() => {
    expect(pending.has(3)).toBe(true);
    throw failure;
  });
  expect(() => sendRpcRequest({ send }, pending, 2, "a", { invalid: 1n })).toThrow(TypeError);
  expect(() => sendRpcRequest({ send }, pending, 3, "b", {})).toThrow(failure);
  expect([...pending]).toEqual([[1, other]]);
  expect(send).toHaveBeenCalledTimes(1);
});

it("keeps a synchronous rejection even when send subsequently throws", async () => {
  const pending = new Map<number, PendingRpc>();
  const send = () => {
    settleRpcResponse(pending, { id: 1, error: errors.hss }, "BackendRpcError");
    throw new Error("late send error");
  };
  await expect(sendRpcRequest({ send }, pending, 1, "plan.apply", {})).rejects.toMatchObject({
    haltd: errors.hss.data,
  });
  expect(pending.size).toBe(0);
});

it("decodes aligned KIND_BYTES wire v2 frames for RTT and external streams", async () => {
  const { client, pushBinary } = await connectClient();
  const received: Array<{ channel: number; offset: bigint; text: string }> = [];
  client.onBytes = (frame) => {
    received.push({
      channel: frame.channel,
      offset: frame.byteOffset,
      text: new TextDecoder().decode(frame.data),
    });
  };
  const payload = new TextEncoder().encode("uart-ok\n");
  const buf = new ArrayBuffer(32 + payload.byteLength);
  const view = new DataView(buf);
  view.setUint8(0, 8); // KIND_BYTES
  view.setUint8(1, 2); // WIRE_VERSION
  view.setUint16(2, 1, true);
  view.setUint32(4, 100, true);
  view.setBigUint64(8, 9007199254740993n, true);
  view.setBigInt64(16, 1_500_000n, true);
  view.setUint32(24, 0, true);
  view.setUint32(28, payload.byteLength, true);
  new Uint8Array(buf, 32).set(payload);

  pushBinary(buf);
  expect(received).toEqual([{ channel: 100, offset: 9007199254740993n, text: "uart-ok\n" }]);
});

it("multiplexes bytes, connection, and disconnect events across multiple SPA subscribers", async () => {
  const { client, reply, pushBinary } = await connectClient();
  expect(client.isConnected).toBe(true);

  const sub1 = vi.fn();
  const sub2 = vi.fn();
  const off1 = client.subscribeBytes(sub1);
  const off2 = client.subscribeBytes(sub2);
  const discSub = vi.fn();
  const offDisc = client.subscribeDisconnected(discSub);

  const payload = new TextEncoder().encode("hi");
  const buf = new ArrayBuffer(32 + payload.byteLength);
  const view = new DataView(buf);
  view.setUint8(0, 8);
  view.setUint8(1, 2);
  view.setUint32(4, 16, true);
  view.setUint32(28, payload.byteLength, true);
  new Uint8Array(buf, 32).set(payload);

  pushBinary(buf);
  expect(sub1).toHaveBeenCalledTimes(1);
  expect(sub2).toHaveBeenCalledTimes(1);

  off1();
  pushBinary(buf);
  expect(sub1).toHaveBeenCalledTimes(1);
  expect(sub2).toHaveBeenCalledTimes(2);
  off2();

  reply({ method: "session.disconnected", params: { reason: "reset" } });
  expect(discSub).toHaveBeenCalledWith({ reason: "reset" });
  offDisc();
});
