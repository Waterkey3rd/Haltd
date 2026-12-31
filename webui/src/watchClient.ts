import type { OperatorBinding as Binding, BrokerStatus, WatchInfo, WatchValue } from "./protocol";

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
interface NodeInfo {
  expr: string;
  name: string;
  type: string;
  rawAddress: number | null;
  size: number | null;
  scalarKind: WatchInfo["scalarKind"];
  bitRange: string | null;
  children: NodeInfo[];
}
interface Snapshot {
  bytes: number[];
  capturedAtNs: number;
  ageNs: number;
}
interface Outcome {
  kind: string;
  code?: string;
  detail?: string;
  reason?: string;
  staleRead?: Snapshot;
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
interface Item {
  info: WatchInfo;
  due: number;
  binding: Binding;
  grant?: Grant;
  ticket?: number;
  writing?: boolean;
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

export function decodeRam(info: Pick<WatchInfo, "size" | "scalarKind">, bytes: number[]) {
  const len = bytes.length;
  if (len !== info.size || ![1, 2, 4, 8].includes(len)) throw new Error("Unexpected scalar width");
  const data = new DataView(Uint8Array.from(bytes).buffer);
  const hex =
    "0x" +
    bytes
      .slice()
      .reverse()
      .map((b) => b.toString(16).padStart(2, "0"))
      .join("");
  const raw = BigInt(hex);
  let value: string;
  switch (info.scalarKind) {
    case "float":
      if (len !== 4 && len !== 8) throw new Error("Unsupported floating-point width");
      value = String(len === 4 ? data.getFloat32(0, true) : data.getFloat64(0, true));
      break;
    case "signed":
      value = String(BigInt.asIntN(len * 8, raw));
      break;
    case "bool":
      value = String(raw !== 0n);
      break;
    case "pointer":
      value = hex;
      break;
    default:
      value = String(raw);
  }
  return { rawHex: hex, value };
}

/** Per-connection scalar tree. No target I/O outside the broker, no write retry. */
export class WatchClient {
  private rows = new Map<number, Item>();
  private nextId = 1;
  private epoch = 0;
  private timer?: ReturnType<typeof setTimeout>;
  private nextStatus = 0;
  private cursor = 0;
  private running = false;
  constructor(
    private rpc: Rpc,
    private emit: (values: WatchValue[]) => void,
    private readonly clientId: string,
    private readonly visible = () => true,
    private readonly pairedFor?: (status: BrokerStatus) => Binding | null,
  ) {}

  reset() {
    this.epoch++;
    clearTimeout(this.timer);
    this.timer = undefined;
    this.rows.clear();
    this.nextStatus = 0;
    this.cursor = 0;
  }
  invalidateReads() {
    for (const item of this.rows.values()) {
      item.revision++;
      item.due = 0;
    }
  }
  private current(item: Item) {
    return this.rows.get(item.info.id) === item;
  }
  private publish(item: Item) {
    if (this.current(item)) this.emit([{ ...item.info }]);
  }
  private status() {
    return this.rpc.call<Status>("broker.status");
  }
  private async resolve(
    expr: string,
    rateHz: number,
    id: number,
    parent: number | null,
    binding: Binding,
  ) {
    const { node, firmwareDigest } = await this.rpc.call<{
      node: NodeInfo;
      firmwareDigest: string;
    }>("symbols.inspect", { expr, depth: 0 });
    if (firmwareDigest !== binding.firmwareDigest) throw new Error("Stale symbol binding");
    return this.create(node, rateHz, id, parent, binding);
  }
  private create(
    node: NodeInfo,
    rateHz: number,
    id: number,
    parent: number | null,
    binding: Binding,
  ): Item {
    const { rawAddress: addr, size, scalarKind, bitRange } = node;
    const scalar =
      addr != null && !!size && !!scalarKind && !bitRange && [1, 2, 4, 8].includes(size);
    const writable =
      scalar && scalarKind === "float" && (size === 4 || size === 8) && addr % size === 0;
    const info: WatchInfo = {
      id,
      parent,
      name: node.name,
      expr: node.expr,
      type: node.type,
      rateHz,
      writable,
      expandable: !scalar && !bitRange,
      plottable: scalar,
      address: scalar ? `0x${addr.toString(16)}` : null,
      size,
      scalarKind,
      bitRange,
      rawHex: null,
      value: "—",
      error: bitRange ? "Bitfield not supported" : null,
      stale: true,
    };
    return { info, binding, revision: 0, due: 0 };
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
    switch (method) {
      case "watch.list":
        return [...this.rows.values()].map((r) => ({ ...r.info }));
      case "watch.add":
      case "watch.modify": {
        if (!p.expr || (method === "watch.modify" && !old)) throw new Error("Unknown watch");
        const status = await this.status();
        const entry = await this.resolve(
          p.expr,
          p.rateHz ?? old?.info.rateHz ?? 5,
          old?.info.id ?? this.nextId++,
          null,
          stamp(status),
        );
        if (epoch !== this.epoch || (old && !this.current(old))) throw new Error("Watch changed");
        if (old) this.remove(id);
        this.rows.set(entry.info.id, entry);
        return { ...entry.info };
      }
      case "watch.remove":
      case "watch.collapse":
        this.remove(id, method === "watch.collapse");
        return;
    }
    if (!old) throw new Error("Unknown watch");
    switch (method) {
      case "watch.setRate": {
        const nextRate = p.rateHz ?? 0;
        const applyRate = (rowId: number) => {
          const row = this.rows.get(rowId);
          if (!row) return;
          row.info.rateHz = nextRate;
          row.due = 0;
          for (const child of this.rows.values()) {
            if (child.info.parent === rowId) applyRate(child.info.id);
          }
        };
        applyRate(id);
        return;
      }
      case "watch.expand": {
        const { node, firmwareDigest } = await this.rpc.call<{
          node: NodeInfo;
          firmwareDigest: string;
        }>("symbols.inspect", { expr: old.info.expr, depth: 1 });
        if (!this.current(old) || firmwareDigest !== old.binding.firmwareDigest)
          throw new Error("Stale symbol binding");
        this.remove(id, true);
        return node.children.map((child) => {
          const entry = this.create(child, old.info.rateHz, this.nextId++, id, old.binding);
          this.rows.set(entry.info.id, entry);
          return { ...entry.info };
        });
      }
      case "watch.write":
        return this.write(old, p.value ?? "");
      default:
        throw new Error("Unsupported preview watch method");
    }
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

  /** One read per tick, below the shared 50 Hz ad-hoc limit. */
  async poll() {
    if (this.running || !this.rows.size) return;
    if (!this.visible()) {
      this.schedule();
      return;
    }
    this.running = true;
    const epoch = this.epoch;
    let selected: Item | undefined;
    try {
      const now = Date.now();
      if (now >= this.nextStatus) {
        const status = await this.status();
        if (epoch !== this.epoch) return;
        this.nextStatus = now + 500;
        for (const item of [...this.rows.values()]) {
          if (!this.current(item)) continue;
          if (
            !same(item.binding, stamp(status)) ||
            status.phaseDetail.kind === "recovery_required"
          ) {
            const i = item.info;
            item.revision++;
            item.ticket = undefined;
            item.grant = undefined;
            Object.assign(i, {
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
            this.publish(item);
            if (status.phaseDetail.kind === "idle" && status.owner) {
              try {
                const next = await this.resolve(i.expr, i.rateHz, i.id, i.parent, stamp(status));
                if (this.current(item)) {
                  this.rows.set(i.id, next);
                  this.publish(next);
                }
              } catch {
                /* Leave the invalidated binding unavailable. */
              }
            }
          } else this.syncGrant(item, status);
        }
      }
      const rows = [...this.rows.values()];
      for (let n = 0; n < rows.length; n++) {
        const item = rows[this.cursor++ % rows.length];
        if (item.info.address && !item.writing && item.due <= now) {
          selected = item;
          break;
        }
      }
      if (!selected) return;
      const { info: i, revision, binding } = selected;
      selected.due = i.rateHz > 0 ? now + 1000 / i.rateHz : Infinity;
      const reply = await this.rpc.call<Feedback>("read.ram", {
        ...binding,
        _clientId: this.clientId,
        addr: i.address,
        len: i.size,
      });
      if (!this.current(selected) || revision !== selected.revision) return;
      if (!same(binding, reply)) {
        this.nextStatus = 0;
        return;
      }
      const out = reply.outcome;
      const snap =
        out.kind === "ram_read"
          ? (out as Outcome & Snapshot & { stale: boolean; origin: string })
          : out.staleRead;
      if (snap) {
        Object.assign(i, decodeRam(i, snap.bytes), {
          error: null,
          capturedAtNs: snap.capturedAtNs,
          ageNs: snap.ageNs,
          origin: "origin" in snap ? snap.origin : "ram_cache",
          stale: "stale" in snap ? snap.stale : true,
        });
      } else
        Object.assign(i, {
          error: out.detail ?? out.reason ?? out.kind,
          stale: true,
          origin: undefined,
          rawHex: null,
          value: "—",
        });
      this.publish(selected);
    } catch (err) {
      if (selected && this.current(selected)) {
        selected.info.error = String(err);
        selected.info.stale = true;
        this.publish(selected);
      }
    } finally {
      this.running = false;
      this.schedule();
    }
  }

  private async write(item: Item, raw: string) {
    const value = Number(raw);
    const i = item.info;
    if (
      !i.writable ||
      i.stale ||
      item.writing ||
      !raw.trim() ||
      !Number.isFinite(value) ||
      (i.size === 4 && !Number.isFinite(Math.fround(value)))
    )
      throw new Error("Requires a fresh, writable RAM float and finite value");
    item.writing = true;
    item.revision++;
    const revision = item.revision;
    const valid = () => this.current(item) && item.revision === revision;
    try {
      const status = await this.status();
      if (!valid() || !same(item.binding, stamp(status))) return;
      if (status.phaseDetail.kind !== "idle") {
        i.tuning = "busy";
        return;
      }
      const binding = this.pairedFor?.(status);
      const previous = item.grant;
      this.syncGrant(item, status);
      if (previous && previous.grantId !== item.grant?.grantId) return;
      const common = { ...item.binding, _clientId: this.clientId, _clientRole: "webui", value };
      if (!binding && !item.grant) {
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
      const reply =
        grant && !binding
          ? await this.rpc.call<Feedback>("param.write", {
              ...common,
              grantId: grant.grantId,
              expectedVersion: grant.version,
            })
          : await this.rpc.call<Feedback>("param.tune", { ...binding, symbol: i.expr, value });
      if (!valid() || !same(item.binding, reply) || item.grant !== grant) return;
      const out = reply.outcome;
      i.tuning = out.code ?? out.kind;
      if (out.kind === "param_confirmed" && out.version !== undefined) {
        if (grant && !binding) grant.version = out.version;
        i.confirmed = out.value;
      } else if (out.kind === "expired" || out.kind === "conflict") {
        item.grant = undefined;
      }
    } finally {
      item.writing = false;
      item.due = 0;
      if (valid()) this.publish(item);
    }
  }
}
