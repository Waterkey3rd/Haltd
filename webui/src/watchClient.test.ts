import { afterEach, expect, it, vi } from "vitest";
import { operator, pairedFor } from "./operator";
import type { WatchInfo, WatchValue } from "./protocol";
import { watchFeedback } from "./views/liveWatch/watchFeedback";
import { decodeRam, WatchClient } from "./watchClient";

afterEach(() => {
  operator.value = null;
  vi.useRealTimers();
});

function setup() {
  vi.useFakeTimers();
  const binding = { sessionId: "s", generation: 1, firmwareDigest: "A" };
  const node = {
    name: "gain",
    expr: "gain",
    type: "float",
    size: 4,
    rawAddress: 0x20000000,
    scalarKind: "float",
    bitRange: null,
  };
  const grant = {
    grantId: 7,
    version: 0,
    addr: "0x20000000",
    sizeBytes: 4,
    symbol: "gain",
    grantee: { id: "web", role: "webui" },
  };
  const status = {
    ...binding,
    target: { firmwareDigest: "A" },
    phaseDetail: { kind: "idle" },
    owner: { role: "dap" },
    activeGrants: [] as (typeof grant)[],
    pendingParams: [] as { ticket: number }[],
  };
  const read = {
    bytes: [0, 0, 192, 63],
    ageNs: 0,
    capturedAtNs: 123,
    origin: "live_ram",
    stale: false,
    kind: "ram_read",
  };
  let outcome: object = { kind: "param_confirmed", version: 1, value: 0 };
  let ram: object = read;
  const call = vi.fn(async (method: string, _params?: object): Promise<unknown> => {
    switch (method) {
      case "broker.status":
        return status;
      case "symbols.inspect":
        return { node, firmwareDigest: status.target.firmwareDigest };
      case "read.ram":
        return {
          sessionId: status.sessionId,
          generation: status.generation,
          firmwareDigest: status.target.firmwareDigest,
          outcome: ram,
        };
      case "param.request":
        return { ticket: 1, kind: "pending_approval" };
      case "param.tune":
      case "param.write":
        return { ...binding, outcome };
      default:
        throw Error(method);
    }
  });
  const updates: WatchValue[] = [];
  const watch = new WatchClient(
    { call: call as <T>(method: string, params?: object) => Promise<T> },
    (values) => updates.push(...values),
    "web",
    undefined,
    pairedFor,
  );
  return {
    watch,
    status,
    grant,
    call,
    updates,
    read,
    setRam: (next: object) => {
      ram = next;
    },
    setWrite: (next: object) => {
      outcome = next;
    },
    add: async () => {
      const row = await watch.dispatch<WatchInfo>("watch.add", { expr: "gain" });
      await watch.poll();
      return row.id;
    },
  };
}

it("decodes signed, bool, little-endian float and wide integer without precision loss", () => {
  expect(decodeRam({ size: 2, scalarKind: "signed" }, [255, 255]).value).toBe("-1");
  expect(decodeRam({ size: 1, scalarKind: "bool" }, [0]).value).toBe("false");
  expect(decodeRam({ size: 4, scalarKind: "float" }, [0, 0, 192, 63]).value).toBe("1.5");
  expect(decodeRam({ size: 8, scalarKind: "unsigned" }, Array(8).fill(255)).value).toBe(
    "18446744073709551615",
  );
});

it("reads through the broker and marks a busy snapshot stale with its age", async () => {
  const x = setup();
  const id = await x.add();
  expect(x.updates.at(-1)).toMatchObject({ origin: "live_ram", value: "1.5", stale: false });
  x.setRam({
    kind: "busy",
    staleRead: { bytes: x.read.bytes, ageNs: 44000000, capturedAtNs: 123 },
  });
  x.watch.invalidateReads();
  await x.watch.poll();
  const row = x.updates.at(-1)!;
  expect(watchFeedback(row, "zh-CN")).toContain("旧值 · ram_cache · 44 ms");
  await expect(x.watch.dispatch("watch.write", { id, value: "0" })).rejects.toThrow();
  expect(x.call.mock.calls.some(([m]) => m.startsWith("watch.") || m.startsWith("param."))).toBe(
    false,
  );
});
it("does not replay a pending request; explicit zero writes use the approved version", async () => {
  const x = setup();
  const id = await x.add();
  await x.watch.dispatch("watch.write", { id, value: "0" });
  expect(x.updates.at(-1)?.tuning).toBe("pending");
  x.status.activeGrants.push(x.grant);
  await vi.advanceTimersByTimeAsync(550);
  expect(x.updates.at(-1)?.tuning).toBe("granted");
  expect(x.call.mock.calls.some(([m]) => m === "param.write")).toBe(false);
  await x.watch.dispatch("watch.write", { id, value: "0" });
  expect(x.call.mock.calls.at(-1)?.[1]).toMatchObject({
    grantId: 7,
    expectedVersion: 0,
    value: 0,
    generation: 1,
  });
  expect(watchFeedback(x.updates.at(-1)!, "en")).toContain("Written · 0");
  x.setWrite({ kind: "conflict" });
  await x.watch.dispatch("watch.write", { id, value: "1" });
  expect(x.call.mock.calls.at(-1)?.[1]).toMatchObject({ expectedVersion: 1 });
  expect(x.updates.at(-1)?.tuning).toBe("conflict");
});
it.each([
  ["denied", "out_of_range", "越界拒绝"],
  ["expired", "expired", "授权过期"],
  ["busy", "busy", "未排队"],
])("maps %s without retry", async (kind, code, label) => {
  const x = setup();
  x.status.activeGrants.push(x.grant);
  const id = await x.add();
  x.setWrite({ kind, code });
  await x.watch.dispatch("watch.write", { id, value: "2" });
  expect(watchFeedback(x.updates.at(-1)!, "zh-CN")).toContain(label);
  await vi.advanceTimersByTimeAsync(800);
  expect(x.call.mock.calls.filter(([m]) => m === "param.write")).toHaveLength(1);
});
it("drops a delayed value after resume and invalidates addresses on recovery", async () => {
  const x = setup();
  await x.add();
  const n = x.updates.length;
  x.watch.invalidateReads();
  const inFlight = x.watch.poll();
  x.watch.invalidateReads();
  await inFlight;
  expect(x.updates).toHaveLength(n);
  x.status.generation++;
  x.status.phaseDetail.kind = "recovery_required";
  await vi.advanceTimersByTimeAsync(550);
  expect(x.updates.at(-1)).toMatchObject({
    stale: true,
    address: null,
    writable: false,
    rawHex: null,
  });
});

it("resumes scheduled polling after reset() cancels a pending timer across re-flash", async () => {
  const x = setup();
  await x.watch.dispatch<WatchInfo>("watch.add", { expr: "gain" });
  await vi.advanceTimersByTimeAsync(30);
  expect(x.updates.at(-1)).toMatchObject({ origin: "live_ram", value: "1.5", stale: false });

  // Simulate session disconnect / second flash rebind while the next 25ms poll timer is pending.
  x.watch.reset();
  x.status.generation++;
  x.setRam({
    bytes: [0, 0, 64, 64],
    ageNs: 0,
    capturedAtNs: 456,
    origin: "live_ram",
    stale: false,
    kind: "ram_read",
  });
  const nextRow = await x.watch.dispatch<WatchInfo>("watch.add", { expr: "gain" });
  await vi.advanceTimersByTimeAsync(30);
  expect(x.updates.at(-1)).toMatchObject({
    id: nextRow.id,
    origin: "live_ram",
    value: "3",
    stale: false,
  });
});

it("resumes scheduled polling when reset() happens while poll() is in flight", async () => {
  const x = setup();
  await x.watch.dispatch<WatchInfo>("watch.add", { expr: "gain" });
  const inFlight = x.watch.poll();
  x.watch.reset();
  x.status.generation++;
  x.setRam({
    bytes: [0, 0, 128, 64],
    ageNs: 0,
    capturedAtNs: 789,
    origin: "live_ram",
    stale: false,
    kind: "ram_read",
  });
  const nextRow = await x.watch.dispatch<WatchInfo>("watch.add", { expr: "gain" });
  await inFlight;
  await vi.advanceTimersByTimeAsync(30);
  expect(x.updates.at(-1)).toMatchObject({
    id: nextRow.id,
    origin: "live_ram",
    value: "4",
    stale: false,
  });
});

it("uses one exact-value tune in paired mode, without a pending grant or replay", async () => {
  const x = setup();
  const id = await x.add();
  operator.value = { sessionId: "s", generation: 1, firmwareDigest: "A" };
  await x.watch.dispatch("watch.write", { id, value: "0" });
  await vi.advanceTimersByTimeAsync(550);
  expect(x.call.mock.calls.filter(([method]) => method.startsWith("param."))).toEqual([
    ["param.tune", { ...operator.value, symbol: "gain", value: 0 }],
  ]);
  expect(x.updates.some((row) => row.tuning === "param_confirmed")).toBe(true);
});
