import { strict as assert } from "node:assert";
import { createServer } from "node:http";
import type { AddressInfo } from "node:net";
import test from "node:test";
import { WebSocketServer } from "ws";
import { BackendRpcError, DataClient } from "../dataClient";
import {
  type RecordingStateNotification,
  type SessionDisconnectedNotification,
  WIRE,
} from "../shared/protocol";

test("WIRE constants match backend binary/event protocol", () => {
  assert.equal(WIRE.KIND_SAMPLES, 1);
  assert.equal(WIRE.KIND_RTT, 2);
  assert.equal(WIRE.KIND_EVENT, 3);
  assert.equal(WIRE.KIND_QUERY, 4);
  assert.equal(WIRE.KIND_QUERY_RAW, 5);
  assert.equal(WIRE.KIND_QUERY_UNCHANGED, 6);
  assert.equal(WIRE.KIND_SPECTRUM, 7);
  assert.equal(WIRE.VERSION, 2);
  assert.equal(WIRE.EVENT_FAULT, 6);
  assert.equal(WIRE.EVENT_DISCONNECTED, 7);
});

test("BackendRpcError preserves diagnostic code, causes, and actions", () => {
  const err = new BackendRpcError("missing elf", -32000, {
    id: 1004,
    code: "E_ELF",
    message: "missing elf",
    causes: ["not built"],
    actions: ["build first"],
  });
  assert.equal(err.rpcCode, -32000);
  assert.equal(err.haltd?.code, "E_ELF");
  assert.deepEqual(err.haltd?.causes, ["not built"]);
  assert.deepEqual(err.haltd?.actions, ["build first"]);
});

test("DataClient ensures daemon, dispatches RPCs, and emits recordState notifications", async () => {
  const server = createServer((req, res) => {
    assert.equal(req.url, "/api/identity");
    res.end(JSON.stringify({ product: "haltd", channel: "stable" }));
  });
  const wss = new WebSocketServer({ server });
  server.listen(0, "127.0.0.1");
  let client: DataClient | undefined;
  let ensureCalled = 0;

  try {
    await new Promise<void>((resolve, reject) => {
      wss.once("listening", () => resolve());
      wss.once("error", reject);
    });
    const port = (wss.address() as AddressInfo).port;

    wss.on("connection", (ws) => {
      ws.on("message", (raw) => {
        const req = JSON.parse(raw.toString()) as { id: number; method: string };
        if (req.method === "record.start") {
          ws.send(
            JSON.stringify({ jsonrpc: "2.0", id: req.id, result: { path: "/tmp/rec.hlrec" } }),
          );
          ws.send(
            JSON.stringify({
              jsonrpc: "2.0",
              method: "record.stateChanged",
              params: {
                active: true,
                path: "/tmp/rec.hlrec",
                startedNs: 1000,
                samples: 42,
                dropped: 0,
                lastRecordingPath: "/tmp/rec.hlrec",
              } satisfies RecordingStateNotification,
            }),
          );
          ws.send(
            JSON.stringify({
              jsonrpc: "2.0",
              method: "session.disconnected",
              params: {
                reason: "USB unplugged",
                rolling: null,
                savedPath: "/tmp/rec.hlrec",
              } satisfies SessionDisconnectedNotification,
            }),
          );
        } else {
          ws.send(
            JSON.stringify({
              jsonrpc: "2.0",
              id: req.id,
              error: {
                code: -32000,
                message: "no ELF",
                data: { id: 1004, code: "E_ELF", message: "no ELF", causes: [], actions: [] },
              },
            }),
          );
        }
      });
    });

    const dc = new DataClient(async () => {
      ensureCalled++;
    }, port);
    client = dc;

    const states: RecordingStateNotification[] = [];
    const disconnects: SessionDisconnectedNotification[] = [];
    dc.on("recordState", (s: RecordingStateNotification) => states.push(s));
    dc.on("disconnected", (d: SessionDisconnectedNotification) => disconnects.push(d));

    await dc.ensureConnected(2000);
    assert.equal(ensureCalled, 1);
    assert.equal(dc.connected, true);
    assert.equal(dc.channel, "stable");

    const res = await dc.call<{ path: string }>("record.start");
    assert.equal(res.path, "/tmp/rec.hlrec");

    await new Promise((r) => setTimeout(r, 30));
    assert.equal(states.length, 1);
    assert.equal(states[0].active, true);
    assert.equal(states[0].samples, 42);
    assert.equal(disconnects.length, 1);
    assert.equal(disconnects[0].reason, "USB unplugged");
    assert.equal(disconnects[0].savedPath, "/tmp/rec.hlrec");

    await assert.rejects(
      () => dc.call("symbols.inspect", { expr: "x" }),
      (err: unknown) => err instanceof BackendRpcError && err.haltd?.code === "E_ELF",
    );
  } finally {
    client?.stop();
    await new Promise<void>((resolve) => wss.close(() => resolve()));
    server.close();
  }
});

test("DataClient waits for verified preview identity before publishing open", async () => {
  const server = createServer((req, res) => {
    assert.equal(req.url, "/api/identity");
    res.end(JSON.stringify({ product: "haltd", channel: "preview" }));
  });
  const wss = new WebSocketServer({ server });
  await new Promise<void>((resolve) => server.listen(0, "127.0.0.1", resolve));
  const client = new DataClient(undefined, (server.address() as AddressInfo).port, "preview");
  try {
    assert.equal(client.channel, undefined);
    await client.ensureConnected();
    assert.equal(client.channel, "preview");
    assert.equal(client.connected, true);
  } finally {
    client.stop();
    await new Promise<void>((resolve) => wss.close(() => resolve()));
    server.close();
  }
});
