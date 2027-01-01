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
  staleRead?: { bytes: number[]; capturedAtNs: number; ageNs: number };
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
type InspectReply =
  (Binding & { node: LiveNode; feedback?: WatchFeedback }) | (Binding & { outcome: Outcome });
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
const writable = (n: LiveNode) =>
  !n.dynamic &&
  n.plottable &&
  !n.bitRange &&
  n.rawAddress != null &&
  n.scalarKind === "float" &&
  (n.size === 4 || n.size === 8) &&
  n.rawAddress % n.size === 0;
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
  writable: writable(n),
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
  private current = (item: Item) => this.rows.get(item.info.id) === item;
  private publish = (item: Item) => this.current(item) && this.emit([{ ...item.info }]);
  private status = () => this.rpc.call<Status>("broker.status");
  private inspectLive = (binding: Binding, expr: string, path: string[], depth: number) =>
    this.rpc.call<InspectReply>("symbols.inspect", {
      ...binding,
      _clientId: this.clientId,
      live: true,
      expr,
      path,
      depth,
    });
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
      due: node.value !== undefined && rateHz > 0 ? Date.now() + 1000 / rateHz : 0,
    };
  }
  private async resolve(
    root: string,
    path: string[],
    rateHz: number,
    id: number,
    parent: number | null,
    binding: Binding,
  ) {
    const reply = await this.inspectLive(binding, root, path, 0);
    if (!same(binding, reply)) throw new Error("Stale symbol binding");
    if ("outcome" in reply)
      throw new Error(reply.outcome.detail ?? reply.outcome.reason ?? reply.outcome.kind);
    return this.makeItem(reply.node, root, path, rateHz, id, parent, binding, reply.feedback);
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
      const status = await this.status();
      const entry = await this.resolve(
        p.expr,
        [],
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
    if (method === "watch.remove" || method === "watch.collapse") {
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
      const reply = await this.inspectLive(old.binding, old.root, old.path, 1);
      if (!this.current(old) || !same(old.binding, reply)) throw new Error("Stale symbol binding");
      if ("outcome" in reply)
        throw new Error(reply.outcome.detail ?? reply.outcome.reason ?? reply.outcome.kind);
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

  /** One live inspect per tick, paced below the shared 50 Hz ad-hoc limit. */
  async poll() {
    if (this.running || !this.rows.size) return;
    if (!this.visible()) return this.schedule();
    this.running = true;
    const epoch = this.epoch;
    let selected: Item | undefined;
    let revision = 0;
    try {
      const now = Date.now();
      if (now >= this.nextStatus) {
        const status = await this.status();
        if (epoch !== this.epoch) return;
        this.nextStatus = now + 500;
        for (const item of [...this.rows.values()]) {
          if (!this.current(item)) continue;
          if (
            item.invalid ||
            !same(item.binding, stamp(status)) ||
            status.phaseDetail.kind === "recovery_required"
          ) {
            const i = item.info;
            item.revision++;
            item.invalid = true;
            item.ticket = item.grant = undefined;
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
                const next = await this.resolve(
                  item.root,
                  item.path,
                  i.rateHz,
                  i.id,
                  i.parent,
                  stamp(status),
                );
                if (this.current(item)) {
                  this.rows.set(i.id, next);
                  this.publish(next);
                }
              } catch {}
            }
          } else this.syncGrant(item, status);
        }
      }
      const rows = [...this.rows.values()];
      for (let n = 0; n < rows.length; n++) {
        const item = rows[this.cursor++ % rows.length];
        if (!item.invalid && !item.writing && item.due <= now) {
          selected = item;
          break;
        }
      }
      if (!selected) return;
      const { info: i, binding } = selected;
      revision = selected.revision;
      selected.due = i.rateHz > 0 ? now + 1000 / i.rateHz : Infinity;
      const reply = await this.inspectLive(binding, selected.root, selected.path, 0);
      if (!this.current(selected) || revision !== selected.revision) return;
      if (!same(binding, reply)) {
        this.nextStatus = 0;
        return;
      }
      if ("outcome" in reply) {
        const out = reply.outcome;
        Object.assign(
          i,
          out.staleRead
            ? {
                error: null,
                capturedAtNs: out.staleRead.capturedAtNs,
                ageNs: out.staleRead.ageNs,
                origin: "ram_cache",
                stale: true,
              }
            : {
                error: out.detail ?? out.reason ?? out.kind,
                stale: true,
                origin: undefined,
                rawHex: null,
                value: "—",
              },
        );
      } else Object.assign(i, nodeFields(reply.node, reply.feedback));
      this.publish(selected);
    } catch (err) {
      if (selected && this.current(selected) && revision === selected.revision) {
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
      } else if (out.kind === "expired" || out.kind === "conflict") item.grant = undefined;
    } finally {
      item.writing = false;
      item.due = 0;
      if (valid()) this.publish(item);
    }
  }
}
