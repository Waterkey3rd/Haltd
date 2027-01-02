import type { OperatorBinding as Binding, BrokerStatus, WatchInfo, WatchValue } from "./protocol";

export const DEFAULT_WATCH_RATE_HZ = 5;

type Rpc = { call<T>(method: string, params?: object): Promise<T> };
type Grant = {
  grantId: number;
  symbol: string;
  addr: string;
  sizeBytes: number;
  version: number;
  grantee: { role: string; id: string };
};
type Status = BrokerStatus & { target: { firmwareDigest: string }; activeGrants: Grant[] };
interface LiveNode {
  expr: string;
  name: string;
  type: string;
  address: string | null;
  rawAddress: number | null;
  size: number | null;
  scalarKind: WatchInfo["scalarKind"];
  bitRange: string | null;
  expandable: boolean;
  plottable: boolean;
  writable?: boolean;
  dynamic?: boolean;
  value?: string | null;
  rawHex?: string | null;
  children: LiveNode[];
}
interface Outcome {
  kind: string;
  code?: string;
  detail?: string;
  reason?: string;
  version?: number;
  value?: number;
}
type Feedback = Binding & { outcome: Outcome };
export interface WatchFeedback {
  origin?: string | null;
  capturedAtNs?: number | null;
  ageNs?: number | null;
  stale?: boolean;
  tuning?: string | null;
  confirmed?: number | null;
}
type ResultItem = { node: LiveNode } | { error: string } | [string, string | null];
type InspectReply = Binding & { minIntervalMs: number } & (
    | { items: ResultItem[]; feedback?: WatchFeedback }
    | { outcome: Outcome }
  );
interface Item {
  info: WatchInfo;
  root: string;
  path: string[];
  due: number;
  binding: Binding;
  grant?: Grant;
  ticket?: number;
  writing?: boolean;
  invalid?: boolean;
  expanded?: boolean;
  dynamic?: boolean;
  grantWritable?: boolean;
  published?: boolean;
  revision: number;
}
const same = (a: Binding, b: Binding) =>
  a.sessionId === b.sessionId &&
  a.generation === b.generation &&
  a.firmwareDigest === b.firmwareDigest;
const stamp = (s: Status): Binding => ({
  sessionId: s.sessionId,
  generation: s.generation,
  firmwareDigest: s.target.firmwareDigest,
});
const grantWritable = (n: LiveNode) =>
  !n.dynamic &&
  n.plottable &&
  !n.bitRange &&
  n.rawAddress != null &&
  n.size != null &&
  writableScalar(n.scalarKind, n.size) &&
  n.rawAddress % n.size === 0;

function writableScalar(kind: WatchInfo["scalarKind"], size: number) {
  switch (kind) {
    case "float":
      return size === 4 || size === 8;
    case "signed":
    case "unsigned":
      return size === 1 || size === 2 || size === 4 || size === 8;
    case "bool":
      return size === 1;
    default:
      return false;
  }
}

function parseWriteValue(raw: string, info: WatchInfo) {
  const text = raw.trim();
  const kind = info.scalarKind;
  if (kind === "signed" || kind === "unsigned") {
    const literal = /^([+-]?)([0-9]+|0x[0-9a-f]+|0b[01]+|0o[0-7]+)$/i.exec(text);
    const value = literal ? (literal[1] === "-" ? -1 : 1) * Number(literal[2]) : NaN;
    const limit = 2 ** (8 * (info.size ?? 0) - (kind === "signed" ? 1 : 0));
    if (!Number.isSafeInteger(value) || value < (kind === "signed" ? -limit : 0) || value >= limit)
      throw new Error("Enter an exactly representable integer in range for this type");
    return value;
  }
  const value =
    kind === "bool" && text === "true" ? 1 : kind === "bool" && text === "false" ? 0 : Number(text);
  if (!text || !Number.isFinite(value)) throw new Error("Enter a finite numeric value");
  if (kind === "bool") {
    if (value !== 0 && value !== 1) throw new Error("Enter true, false, 1 or 0");
  } else if (info.size === 4 && !Number.isFinite(Math.fround(value))) {
    throw new Error("Value overflows a 32-bit float");
  }
  return value;
}

const nodeFields = (n: LiveNode, fb?: WatchFeedback) => ({
  name: n.name,
  expr: n.expr,
  type: n.type,
  address: n.address ?? (n.rawAddress != null ? `0x${n.rawAddress.toString(16)}` : null),
  size: n.size,
  scalarKind: n.scalarKind,
  bitRange: n.bitRange,
  expandable: n.expandable,
  plottable: n.plottable,
  writable: n.writable ?? grantWritable(n),
  rawHex: n.rawHex ?? null,
  value: n.value ?? "—",
  error: null,
  origin: fb?.origin ?? undefined,
  capturedAtNs: fb?.capturedAtNs ?? undefined,
  ageNs: fb?.ageNs ?? undefined,
  stale: n.value === undefined ? true : (fb?.stale ?? false),
});

/** Per-connection live watch tree backed by brokered `symbols.inspect` and `param.*`. */
export class WatchClient {
  private rows = new Map<number, Item>();
  private nextId = 1;
  private epoch = 0;
  private timer?: ReturnType<typeof setTimeout>;
  private nextStatus = 0;
  private reads = Promise.resolve();
  private nextRead = 0;
  private pending = 0;
  private batchLimit = 128;
  private running = false;
  constructor(
    private rpc: Rpc,
    private emit: (values: WatchValue[]) => void,
    private readonly clientId: string,
    private readonly visible = () => true,
    private readonly pairedFor?: (status: BrokerStatus) => Binding | null,
    private readonly inView: (id: number) => boolean = () => true,
  ) {}

  reset() {
    this.epoch++;
    clearTimeout(this.timer);
    this.timer = undefined;
    this.rows.clear();
    this.batchLimit = 128;
    this.nextStatus = 0;
  }
  invalidateReads() {
    for (const item of this.rows.values()) {
      item.revision++;
      item.due = 0;
    }
  }
  private current = (item: Item) => this.rows.get(item.info.id) === item;
  private publish = (item: Item) => this.current(item) && this.emit([{ ...item.info }]);
  private status = () => this.rpc.call<Status>("broker.status");
  private queueIo<T>(run: () => Promise<T>) {
    this.pending++;
    const request = this.reads.then(run).finally(() => {
      this.pending--;
    });
    this.reads = request.then(
      () => {},
      () => {},
    );
    return request;
  }

  // All reads share one requester. The broker charges at completion, so serial
  // execution alone cannot prevent an expand immediately following a poll.
  private inspect(
    binding: Binding,
    items: { expr: string; path: string[] }[],
    depth = 0,
    valuesOnly = false,
  ) {
    const epoch = this.epoch;
    return this.queueIo(async () => {
      for (let attempt = 0; ; attempt++) {
        // Timers can wake early. Measure elapsed time on a monotonic clock.
        for (let delay = this.nextRead - performance.now(); delay > 0; ) {
          await new Promise((resolve) => setTimeout(resolve, Math.ceil(delay)));
          if (epoch !== this.epoch) throw new Error("Watch changed");
          delay = this.nextRead - performance.now();
        }
        if (epoch !== this.epoch) throw new Error("Watch changed");
        const reply = await this.rpc.call<InspectReply>("symbols.inspect", {
          ...binding,
          _clientId: this.clientId,
          live: true,
          items,
          depth,
          valuesOnly,
        });
        this.nextRead = performance.now() + reply.minIntervalMs;
        if (!same(binding, reply)) throw new Error("Stale symbol binding");
        if ("outcome" in reply && reply.outcome.code === "rate_limited" && attempt === 0) continue;
        return reply;
      }
    });
  }
  private descriptor(reply: InspectReply, index = 0) {
    if ("outcome" in reply)
      throw new Error(reply.outcome.detail ?? reply.outcome.reason ?? reply.outcome.kind);
    const item = reply.items[index];
    if (!item || Array.isArray(item)) throw new Error("Missing inspect descriptor");
    if ("error" in item) throw new Error(item.error);
    return { node: item.node, feedback: reply.feedback };
  }
  private makeItem(
    node: LiveNode,
    root: string,
    path: string[],
    rateHz: number,
    id: number,
    parent: number | null,
    binding: Binding,
    fb?: WatchFeedback,
  ): Item {
    return {
      info: { id, parent, rateHz, ...nodeFields(node, fb) },
      root,
      path,
      binding,
      revision: 0,
      dynamic: node.dynamic,
      grantWritable: grantWritable(node),
      due: node.value !== undefined && rateHz > 0 ? Date.now() + 1000 / rateHz : 0,
    };
  }
  async restore(saved: { expr: string; rateHz: number }[]) {
    this.reset();
    const epoch = this.epoch;
    const binding = stamp(await this.status());
    const rows: (WatchInfo | Error)[] = [];
    // Sizes are unknown until the first inspect. Reserve room for dereferences.
    for (let i = 0; i < saved.length; i += 12) {
      if (epoch !== this.epoch) throw new Error("Watch changed");
      const group = saved.slice(i, i + 12);
      const reply = await this.inspect(
        binding,
        group.map(({ expr }) => ({ expr, path: [] })),
      );
      if (epoch !== this.epoch) throw new Error("Watch changed");
      for (const [index, { expr, rateHz }] of group.entries()) {
        try {
          const { node, feedback } = this.descriptor(reply, index);
          const row = this.makeItem(node, expr, [], rateHz, this.nextId++, null, binding, feedback);
          this.rows.set(row.info.id, row);
          rows.push({ ...row.info });
        } catch (err) {
          rows.push(err instanceof Error ? err : new Error(String(err)));
        }
      }
    }
    this.schedule();
    return rows;
  }
  private remove(id: number, keep = false) {
    for (const row of this.rows.values()) if (row.info.parent === id) this.remove(row.info.id);
    if (!keep) this.rows.delete(id);
  }
  async dispatch<T>(method: string, params: object = {}): Promise<T> {
    const result = await this.handle(method, params);
    this.schedule();
    return result as T;
  }
  private async handle(
    method: string,
    p: { id?: number; expr?: string; rateHz?: number; value?: string },
  ) {
    const id = p.id ?? 0;
    const old = this.rows.get(id);
    const epoch = this.epoch;
    if (method === "watch.list") return [...this.rows.values()].map((r) => ({ ...r.info }));
    if (method === "watch.add" || method === "watch.modify") {
      if (!p.expr || (method === "watch.modify" && !old)) throw new Error("Unknown watch");
      const binding = stamp(await this.status());
      if (epoch !== this.epoch) throw new Error("Watch changed");
      const { node, feedback } = this.descriptor(
        await this.inspect(binding, [{ expr: p.expr, path: [] }]),
      );
      const entry = this.makeItem(
        node,
        p.expr,
        [],
        p.rateHz ?? old?.info.rateHz ?? DEFAULT_WATCH_RATE_HZ,
        old?.info.id ?? this.nextId++,
        null,
        binding,
        feedback,
      );
      if (epoch !== this.epoch || (old && !this.current(old))) throw new Error("Watch changed");
      if (old) this.remove(id);
      this.rows.set(entry.info.id, entry);
      return { ...entry.info };
    }
    if (method === "watch.remove" || method === "watch.collapse") {
      if (old) {
        old.expanded = false;
        old.revision++;
        old.due = 0;
      }
      this.batchLimit = 128;
      this.remove(id, method === "watch.collapse");
      return;
    }
    if (!old) throw new Error("Unknown watch");
    if (method === "watch.setRate") {
      const nextRate = p.rateHz ?? 0;
      const apply = (rowId: number) => {
        const row = this.rows.get(rowId);
        if (!row) return;
        row.info.rateHz = nextRate;
        row.due = 0;
        for (const c of this.rows.values()) if (c.info.parent === rowId) apply(c.info.id);
      };
      apply(id);
      return;
    }
    if (method === "watch.expand") {
      const revision = ++old.revision;
      const reply = this.descriptor(
        await this.inspect(old.binding, [{ expr: old.root, path: old.path }], 1),
      );
      if (!this.current(old) || old.revision !== revision) throw new Error("Watch changed");
      old.expanded = true;
      old.dynamic = reply.node.dynamic;
      this.remove(id, true);
      return reply.node.children.map((child) => {
        const entry = this.makeItem(
          child,
          old.root,
          [...old.path, child.name],
          old.info.rateHz,
          this.nextId++,
          id,
          old.binding,
        );
        this.rows.set(entry.info.id, entry);
        return { ...entry.info };
      });
    }
    if (method === "watch.write") return this.write(old, p.value ?? "");
    throw new Error("Unsupported preview watch method");
  }
  private schedule() {
    if (!this.timer && !this.running && this.rows.size)
      this.timer = setTimeout(() => {
        this.timer = undefined;
        void this.poll();
      }, 25);
  }
  private syncGrant(item: Item, status: Status) {
    const i = item.info;
    if (!i.writable || !i.address) return;
    const grant = [...status.activeGrants]
      .reverse()
      .find(
        (g) =>
          g.grantee.id === this.clientId &&
          g.grantee.role === "webui" &&
          g.symbol === i.expr &&
          Number(g.addr) === Number(i.address) &&
          g.sizeBytes === i.size,
      );
    if (grant && item.grant?.grantId !== grant.grantId) {
      item.grant = { ...grant };
      item.ticket = undefined;
      i.tuning = "granted";
      this.publish(item);
    } else if (item.ticket && !status.pendingParams?.some((p) => p.ticket === item.ticket)) {
      item.ticket = undefined;
      i.tuning = "closed";
      this.publish(item);
    } else if (!grant && item.grant) {
      item.grant = undefined;
      i.tuning = "expired";
      this.publish(item);
    }
  }

  async poll() {
    if (this.running || !this.rows.size) return;
    if (!this.visible() || this.pending) return this.schedule();
    this.running = true;
    const epoch = this.epoch;
    const changes: WatchValue[] = [];
    try {
      const now = Date.now();
      let rebind: Binding | undefined;
      if (now >= this.nextStatus) {
        const status = await this.status();
        if (epoch !== this.epoch) return;
        this.nextStatus = now + 500;
        const binding = stamp(status);
        for (const item of this.rows.values()) {
          if (
            !item.invalid &&
            (!same(item.binding, binding) || status.phaseDetail.kind === "recovery_required")
          ) {
            item.revision++;
            item.invalid = true;
            item.ticket = item.grant = undefined;
            Object.assign(item.info, {
              value: "—",
              rawHex: null,
              address: null,
              stale: true,
              writable: false,
              origin: undefined,
              ageNs: undefined,
              capturedAtNs: undefined,
              tuning: undefined,
              confirmed: undefined,
              error: status.phaseDetail.reason ?? "Binding changed",
            });
            changes.push({ ...item.info });
          } else if (!item.invalid) this.syncGrant(item, status);
        }
        if (changes.length) this.emit(changes.splice(0));
        if (
          status.phaseDetail.kind === "idle" &&
          status.owner &&
          [...this.rows.values()].some((x) => x.invalid)
        )
          rebind = binding;
      }
      if (this.pending) return;
      const due = [...this.rows.values()].filter(
        (row) =>
          !row.writing &&
          (rebind
            ? row.invalid
            : !row.invalid &&
              row.due <= now &&
              this.inView(row.info.id) &&
              (!row.expanded || row.dynamic || row.info.scalarKind === "pointer")),
      );
      if (!due.length) return;
      // Oldest deadline first also rotates large trees across bounded batches.
      due.sort((a, b) => a.due - b.due);
      const binding = rebind ?? due[0].binding;
      const batch: { row: Item; revision: number }[] = [];
      let bytes = 0;
      for (const row of due) {
        if (!rebind && !same(row.binding, binding)) continue;
        // Include the maximum merge gap and leave 512 bytes for indirect reads.
        bytes += Math.min(256, row.info.size ?? 4) + 8;
        if (bytes > 4096 - 512 || batch.length >= this.batchLimit) break;
        batch.push({ row, revision: row.revision });
        row.due = row.info.rateHz > 0 ? now + 1000 / row.info.rateHz : Infinity;
      }
      const valuesOnly = !rebind && batch.every(({ row }) => row.published && !row.info.stale);
      const reply = await this.inspect(
        binding,
        batch.map(({ row }) => ({ expr: row.root, path: row.path })),
        0,
        valuesOnly,
      ).catch(
        (err): InspectReply => ({ ...binding, minIntervalMs: 0, outcome: { kind: String(err) } }),
      );
      if (epoch !== this.epoch) return;
      // Repartition a rejected batch on a later tick. Keep single-item rejections visible.
      if (
        "outcome" in reply &&
        (reply.outcome.code === "budget_exceeded" || reply.outcome.code === "stale_operation") &&
        batch.length > 1
      ) {
        this.batchLimit = Math.ceil(batch.length / 2);
        for (const { row, revision } of batch) if (row.revision === revision) row.due = 0;
        if (reply.outcome.code === "budget_exceeded") return;
      }
      for (const [index, { row, revision }] of batch.entries()) {
        if (!this.current(row) || row.revision !== revision) continue;
        const i = row.info;
        const result = "items" in reply ? reply.items[index] : undefined;
        const out = "outcome" in reply ? reply.outcome : undefined;
        const feedback = "feedback" in reply ? reply.feedback : undefined;
        const before = { ...i };
        if (result && !Array.isArray(result) && "node" in result) {
          Object.assign(i, nodeFields(result.node, feedback));
          row.dynamic = result.node.dynamic;
          row.grantWritable = grantWritable(result.node);
          row.binding = binding;
          row.invalid = false;
        } else if (Array.isArray(result)) {
          Object.assign(i, feedback, { value: result[0], rawHex: result[1], error: null });
        } else if (result && "error" in result && i.origin) {
          // A child path may no longer resolve. Keep its last value visible,
          // but only a successful inspection can restore its address.
          Object.assign(i, {
            error: result.error,
            ageNs: undefined,
            stale: true,
            address: null,
            writable: false,
            plottable: false,
          });
        } else if (
          out?.kind === "busy" ||
          out?.code === "rate_limited" ||
          out?.code === "stale_operation"
        ) {
          // Keep the row's own value and capture time. A busy read may refer to
          // a pointer or a different row in the batch.
          Object.assign(i, {
            error: out.detail ?? out.reason ?? out.kind,
            ageNs: undefined,
            stale: true,
          });
        } else {
          const error =
            result && "error" in result
              ? result.error
              : (out?.detail ?? out?.reason ?? out?.kind ?? "Missing result");
          Object.assign(i, {
            error,
            stale: true,
            origin: undefined,
            rawHex: null,
            value: "—",
            address: null,
            writable: false,
            plottable: false,
            capturedAtNs: undefined,
            ageNs: undefined,
          });
        }
        if (
          !row.published ||
          (Object.keys(i) as (keyof WatchInfo)[]).some(
            (k) => k !== "capturedAtNs" && k !== "ageNs" && before[k] !== i[k],
          )
        )
          changes.push({ ...i });
        row.published = true;
      }
    } catch {
      this.nextStatus = 0;
    } finally {
      if (epoch === this.epoch && changes.length) this.emit(changes);
      this.running = false;
      this.schedule();
    }
  }

  private async write(item: Item, raw: string) {
    const i = item.info;
    if (!i.writable || i.stale || item.writing)
      throw new Error("Requires a fresh, writable RAM scalar");
    if (!raw.trim()) throw new Error("Enter a value");
    item.writing = true;
    item.revision++;
    const revision = item.revision;
    const valid = () => this.current(item) && item.revision === revision;
    try {
      await this.queueIo(() => this.writeOnce(item, raw, valid));
    } finally {
      item.writing = false;
      item.due = 0;
      if (valid()) this.publish(item);
    }
  }

  private async writeOnce(item: Item, raw: string, valid: () => boolean) {
    const i = item.info;
    const status = await this.status();
    if (!valid() || !same(item.binding, stamp(status))) return;
    if (status.phaseDetail.kind !== "idle") {
      i.tuning = "busy";
      return;
    }
    const binding = this.pairedFor?.(status);
    if (binding) {
      await this.rpc.call<{ written: boolean }>("symbols.write", {
        ...binding,
        expr: item.root,
        path: item.path,
        address: i.address,
        value: raw,
      });
      if (valid()) {
        i.tuning = "param_confirmed";
        i.confirmed = undefined;
        for (const row of this.rows.values()) {
          row.due = 0;
          if (row !== item) row.revision++;
        }
      }
      return;
    }
    if (!item.grantWritable) throw new Error("Pair with the active debugger to edit this value");
    const value = parseWriteValue(raw, i);
    const previous = item.grant;
    this.syncGrant(item, status);
    if (previous && previous.grantId !== item.grant?.grantId) return;
    const common = { ...item.binding, _clientId: this.clientId, _clientRole: "webui", value };
    if (!item.grant) {
      if (item.ticket) return;
      const request = await this.rpc.call<{ ticket: number }>("param.request", {
        ...common,
        symbol: i.expr,
      });
      if (valid()) {
        item.ticket = request.ticket;
        i.tuning = "pending";
      }
      return;
    }
    const grant = item.grant;
    const reply = await this.rpc.call<Feedback>("param.write", {
      ...common,
      grantId: grant.grantId,
      expectedVersion: grant.version,
    });
    if (!valid() || !same(item.binding, reply) || item.grant !== grant) return;
    const out = reply.outcome;
    i.tuning = out.code ?? out.kind;
    if (out.kind === "param_confirmed" && out.version !== undefined) {
      grant.version = out.version;
      i.confirmed = out.value;
    } else if (out.kind === "expired" || out.kind === "conflict") item.grant = undefined;
  }
}
