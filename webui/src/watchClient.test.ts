import { afterEach, expect, it, vi } from "vitest";
import { operator, pairedFor } from "./operator";
import type { WatchInfo, WatchValue } from "./protocol";
import { watchFeedback } from "./views/liveWatch/watchFeedback";
import { WatchClient } from "./watchClient";

afterEach(() => {
  operator.value = null;
  vi.useRealTimers();
});

function setup(minIntervalMs = 0, inView?: (id: number) => boolean) {
  vi.useFakeTimers({ toFake: ["Date", "performance", "setTimeout", "clearTimeout"] });
  const binding = { sessionId: "s", generation: 1, firmwareDigest: "A" };
  let node: Record<string, unknown> = {
    name: "gain",
    expr: "gain",
    type: "float",
    address: "0x20000000",
    rawAddress: 0x20000000,
    size: 4,
    scalarKind: "float",
    bitRange: null,
    expandable: false,
    plottable: true,
    dynamic: false,
    value: "1.5",
    rawHex: "0x3fc00000",
    children: [],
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
  let feedback: Record<string, unknown> = {
    origin: "live_ram",
    capturedAtNs: 123,
    ageNs: 0,
    stale: false,
  };
  let inspectOutcome: object | null = null;
  let writeOutcome: object = { kind: "param_confirmed", version: 1, value: 0 };
  const call = vi.fn(async (method: string, params?: Record<string, unknown>): Promise<unknown> => {
    switch (method) {
      case "broker.status":
        return status;
      case "symbols.inspect": {
        expect(params?.live).toBe(true);
        const stamp = {
          sessionId: status.sessionId,
          generation: status.generation,
          firmwareDigest: status.target.firmwareDigest,
        };
        if (inspectOutcome) return { ...stamp, minIntervalMs, outcome: inspectOutcome };
        return {
          ...stamp,
          minIntervalMs,
          items: ((params?.items ?? []) as unknown[]).map(() =>
            params?.valuesOnly && !node.dynamic ? [node.value, node.rawHex] : { node },
          ),
          feedback,
        };
      }
      case "symbols.write":
        return { written: true };
      case "param.request":
        return { ticket: 1, kind: "pending_approval" };
      case "param.tune":
      case "param.write":
        return { ...binding, outcome: writeOutcome };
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
    inView,
  );
  return {
    watch,
    status,
    grant,
    call,
    updates,
    setNode: (patch: Record<string, unknown>) => {
      node = { ...node, ...patch };
    },
    setFeedback: (next: Record<string, unknown>) => {
      feedback = next;
    },
    setOutcome: (next: object | null) => {
      inspectOutcome = next;
    },
    setWrite: (next: object) => {
      writeOutcome = next;
    },
    add: async () => {
      const row = await watch.dispatch<WatchInfo>("watch.add", { expr: "gain" });
      watch.invalidateReads();
      await watch.poll();
      return row.id;
    },
  };
}

it("retains the last value and its capture time when a read is busy", async () => {
  const x = setup();
  const id = await x.add();
  expect(x.updates.at(-1)).toMatchObject({ origin: "live_ram", value: "1.5", stale: false });
  x.setOutcome({
    kind: "busy",
    staleRead: { bytes: [1, 2, 3, 4], ageNs: 44000000, capturedAtNs: 456 },
  });
  x.watch.invalidateReads();
  await x.watch.poll();
  const row = x.updates.at(-1)!;
  expect(row).toMatchObject({ value: "1.5", rawHex: "0x3fc00000", capturedAtNs: 123, stale: true });
  expect(watchFeedback(row, "zh-CN")).toContain("旧值 · live_ram");
  await expect(x.watch.dispatch("watch.write", { id, value: "0" })).rejects.toThrow();
  expect(
    x.call.mock.calls.some(
      ([m]) => m === "read.ram" || m === "read.watch" || m.startsWith("param."),
    ),
  ).toBe(false);
});

it("shows the previous value on evaluation timeout and restores the new value on success", async () => {
  const x = setup();
  const id = await x.add();
  x.setOutcome({
    kind: "denied",
    code: "stale_operation",
    detail: "expression evaluation timed out",
  });
  x.watch.invalidateReads();
  await x.watch.poll();
  expect(x.updates.at(-1)).toMatchObject({ id, value: "1.5", stale: true, capturedAtNs: 123 });
  x.setOutcome(null);
  x.setNode({ value: "2", rawHex: "0x40000000" });
  x.watch.invalidateReads();
  await x.watch.poll();
  expect(x.updates.at(-1)).toMatchObject({ id, value: "2", error: null, stale: false });
});

it("expands dynamic containers and polls child paths without exposing writable on dynamic nodes", async () => {
  const x = setup();
  x.setNode({
    name: "g_opt",
    expr: "g_opt",
    type: "std::optional<float>&",
    address: "0x20000100",
    rawAddress: 0x20000100,
    size: 8,
    scalarKind: null,
    expandable: true,
    plottable: false,
    dynamic: true,
    value: "2.5",
    children: [
      {
        name: "value",
        expr: "g_opt.value",
        type: "float",
        address: "0x20000100",
        rawAddress: 0x20000100,
        size: 4,
        scalarKind: "float",
        bitRange: null,
        expandable: false,
        plottable: false,
        dynamic: true,
        children: [],
      },
    ],
  });
  const root = await x.watch.dispatch<WatchInfo>("watch.add", { expr: "g_opt" });
  expect(root.value).toBe("2.5");
  expect(root.writable).toBe(false);
  const kids = await x.watch.dispatch<WatchInfo[]>("watch.expand", { id: root.id });
  expect(kids).toHaveLength(1);
  expect(kids[0].expr).toBe("g_opt.value");
  expect(kids[0].writable).toBe(false);
  const lastInspect = x.call.mock.calls.at(-1);
  expect(lastInspect?.[0]).toBe("symbols.inspect");
  expect(lastInspect?.[1]).toMatchObject({
    live: true,
    items: [{ expr: "g_opt", path: [] }],
    depth: 1,
  });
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
  await vi.advanceTimersByTimeAsync(220);
  expect(x.updates.at(-1)).toMatchObject({ origin: "live_ram", value: "1.5", stale: false });

  x.watch.reset();
  x.status.generation++;
  x.setNode({ value: "3", rawHex: "0x40400000" });
  x.setFeedback({ origin: "live_ram", capturedAtNs: 456, ageNs: 0, stale: false });
  const nextRow = await x.watch.dispatch<WatchInfo>("watch.add", { expr: "gain" });
  await vi.advanceTimersByTimeAsync(220);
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
  x.watch.invalidateReads();
  const inFlight = x.watch.poll();
  x.watch.reset();
  x.status.generation++;
  x.setNode({ value: "4", rawHex: "0x40800000" });
  x.setFeedback({ origin: "live_ram", capturedAtNs: 789, ageNs: 0, stale: false });
  const nextRow = await x.watch.dispatch<WatchInfo>("watch.add", { expr: "gain" });
  await inFlight;
  await vi.advanceTimersByTimeAsync(220);
  expect(x.updates.at(-1)).toMatchObject({
    id: nextRow.id,
    origin: "live_ram",
    value: "4",
    stale: false,
  });
});

it("sends one typed edit in paired mode, without a pending grant or replay", async () => {
  const x = setup();
  const id = await x.add();
  operator.value = { sessionId: "s", generation: 1, firmwareDigest: "A" };
  await x.watch.dispatch("watch.write", { id, value: "0" });
  await vi.advanceTimersByTimeAsync(550);
  expect(x.call.mock.calls.filter(([method]) => method === "symbols.write")).toEqual([
    [
      "symbols.write",
      { ...operator.value, expr: "gain", path: [], address: "0x20000000", value: "0" },
    ],
  ]);
  expect(x.call.mock.calls.some(([method]) => method.startsWith("param."))).toBe(false);
  expect(x.updates.some((row) => row.tuning === "param_confirmed")).toBe(true);
});

it.each([
  { kind: "enum", size: 1, input: "Mode::High" },
  { kind: "unsigned", size: 8, input: "18446744073709551615" },
  { kind: "pointer", size: 4, input: "0x20000100" },
  { kind: "bool", size: 1, input: "true" },
])("forwards the exact $kind text to the paired controller", async ({ kind, size, input }) => {
  const x = setup();
  x.setNode({ scalarKind: kind, size, writable: true });
  const row = await x.watch.dispatch<WatchInfo>("watch.add", { expr: "gain" });
  expect(row).toMatchObject({ rateHz: 5, writable: true });
  operator.value = { sessionId: "s", generation: 1, firmwareDigest: "A" };
  await x.watch.dispatch("watch.write", { id: row.id, value: input });
  expect(x.call.mock.calls.filter(([method]) => method === "symbols.write")).toEqual([
    [
      "symbols.write",
      { ...operator.value, expr: "gain", path: [], address: "0x20000000", value: input },
    ],
  ]);
});

it("submits an edit after an in-flight watch read, without replaying the edit", async () => {
  const x = setup();
  const id = await x.add();
  operator.value = { sessionId: "s", generation: 1, firmwareDigest: "A" };
  let release = () => {};
  const held = new Promise<void>((resolve) => {
    release = resolve;
  });
  const call = x.call.getMockImplementation()!;
  x.call.mockImplementationOnce(async (method, params) => {
    expect(method).toBe("symbols.inspect");
    await held;
    return call(method, params);
  });
  x.watch.invalidateReads();
  const poll = x.watch.poll();
  const edit = x.watch.dispatch("watch.write", { id, value: "2.5" });
  await vi.advanceTimersByTimeAsync(10);
  expect(x.call.mock.calls.filter(([method]) => method === "symbols.write")).toHaveLength(0);
  release();
  await Promise.all([poll, edit]);
  expect(x.call.mock.calls.filter(([method]) => method === "symbols.write")).toHaveLength(1);
});

it("batches only visible children, skips the expanded parent and publishes changes once", async () => {
  const x = setup(0, (id) => id <= 41);
  x.setNode({
    expandable: true,
    children: Array.from({ length: 100 }, (_, i) => ({
      name: `field${i}`,
      expr: `s.field${i}`,
      size: 4,
    })),
  });
  const parent = await x.watch.dispatch<WatchInfo>("watch.add", { expr: "s" });
  await x.watch.dispatch("watch.expand", { id: parent.id });
  x.call.mockClear();
  x.watch.invalidateReads();
  await x.watch.poll();
  const reads = x.call.mock.calls.filter(([method]) => method === "symbols.inspect");
  expect(reads).toHaveLength(1);
  const items = reads[0][1]?.items as { path: string[] }[];
  expect(items).toHaveLength(40);
  expect(items.every((item) => item.path.length === 1)).toBe(true);
  expect(x.updates).toHaveLength(40);
  x.watch.invalidateReads();
  await x.watch.poll();
  expect(x.call.mock.calls.at(-1)?.[1]?.valuesOnly).toBe(true);
  expect(x.updates).toHaveLength(40);
  await x.watch.dispatch("watch.collapse", { id: parent.id });
  await x.watch.poll();
  expect(x.call.mock.calls.at(-1)?.[1]?.items).toEqual([{ expr: "s", path: [] }]);
});

it("paces a click behind a scheduled poll using the broker completion interval", async () => {
  const x = setup(20);
  const parent = await x.watch.dispatch<WatchInfo>("watch.add", { expr: "gain" });
  vi.setSystemTime(Date.now() + 60_000);
  x.watch.invalidateReads();
  const polling = x.watch.poll();
  await vi.advanceTimersByTimeAsync(1);
  const reads = () => x.call.mock.calls.filter(([m]) => m === "symbols.inspect");
  expect(reads()).toHaveLength(1);
  const expand = x.watch.dispatch("watch.expand", { id: parent.id });
  await vi.advanceTimersByTimeAsync(19);
  await polling;
  expect(reads()).toHaveLength(2);
  await vi.advanceTimersByTimeAsync(19);
  expect(reads()).toHaveLength(2);
  await vi.advanceTimersByTimeAsync(1);
  await expand;
  expect(reads()).toHaveLength(3);
  expect(reads()[2][1]?.depth).toBe(1);
});

it("rotates 200 due nodes through two bounded batches without starving the tail", async () => {
  const x = setup();
  for (let i = 0; i < 200; i++) await x.watch.dispatch("watch.add", { expr: `v${i}` });
  x.call.mockClear();
  x.watch.invalidateReads();
  await x.watch.poll();
  await x.watch.poll();
  expect(
    x.call.mock.calls
      .filter(([m]) => m === "symbols.inspect")
      .map(([, p]) => ((p?.items ?? []) as unknown[]).length),
  ).toEqual([128, 72]);
  expect(new Set(x.updates.map((v) => v.id)).size).toBe(200);
});

it.each(["budget_exceeded", "stale_operation"])(
  "restores roots in batches and repartitions after %s",
  async (code) => {
    const x = setup();
    const roots = Array.from({ length: 20 }, (_, i) => ({ expr: `g${i}`, rateHz: 10 }));
    const rows = await x.watch.restore(roots);
    expect(rows).toHaveLength(20);
    const reads = () => x.call.mock.calls.filter(([m]) => m === "symbols.inspect");
    expect(reads()).toHaveLength(2);
    x.watch.invalidateReads();
    x.setOutcome({ kind: "denied", code });
    await x.watch.poll();
    x.setOutcome(null);
    await x.watch.poll();
    await x.watch.poll();
    expect(reads().at(-1)?.[1]?.items).toHaveLength(10);
    expect(x.updates.filter((row) => !row.stale)).toHaveLength(20);
  },
);
