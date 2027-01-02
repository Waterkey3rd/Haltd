/**
 * Direct `@preact/signals` Live Watch store backed by the shared daemon `Client`
 * WebSocket + `WatchClient`.
 */

import { batch, type Signal, signal } from "@preact/signals";
import { appendEditorSignals } from "../../captureClient";
import type { Client } from "../../client";
import { isEmbeddedInIdeHost, runHostAction, subscribeHostCommands } from "../../core/hostBridge";
import { operator, pairedFor } from "../../operator";
import type { OperatorBinding, WatchInfo, WatchValue } from "../../protocol";
import {
  ALL_OPTIONAL_COLUMNS,
  type ColumnWidths,
  DEFAULT_COLUMN_WIDTHS,
  type SymbolCompletionItem,
  type TargetRunState,
  type WatchColumnKey,
  type WatchFormat,
  type WatchpointAccess,
  type WatchRowNode,
} from "../../shared/liveWatchProtocol";
import { forgetDescendants, reorderWatchRoots, visitWatchTree } from "../../shared/watchTree";
import { DEFAULT_WATCH_RATE_HZ, WatchClient } from "../../watchClient";
import {
  type LocalBinding,
  type LocalScope,
  localPin,
  localWatchInfo,
  makeWatchRow,
  type OfflineNode,
  offlineWatchInfo,
  type Watchpoint,
} from "./watchDebug";
import { loadPrefs, prefsKey, type SavedPrefs } from "./watchPrefs";

export interface RowSignalEntry {
  readonly row: Signal<WatchRowNode>;
  readonly freshPulse: Signal<number>;
}

const LOCALS_ID = Number.MIN_SAFE_INTEGER;
export class WatchStore {
  readonly isStandalone = !isEmbeddedInIdeHost();
  readonly freshnessMs = 2500;
  readonly rowSigs = new Map<number, RowSignalEntry>();
  readonly rowOrder = signal<number[]>([]);
  readonly columns = signal<WatchColumnKey[]>([...ALL_OPTIONAL_COLUMNS]);
  readonly widths = signal<ColumnWidths>({ ...DEFAULT_COLUMN_WIDTHS });
  readonly runState = signal<TargetRunState>("disconnected");
  readonly connected = signal(false);
  readonly errorMsg = signal<string | null>(null);
  readonly revealId = signal<number | null>(null);
  readonly focusAddSeq = signal(0);

  private workspace: string | null;
  private readonly prefs: SavedPrefs;
  private readonly nodes = new Map<number, WatchRowNode>();
  private readonly children = new Map<number, number[]>();
  private rootIds: number[] = [];
  private localBinding?: LocalBinding;
  private frameId?: number;
  private threadId?: number;
  private localsKey = "";
  private localsRevision = 0;
  private stopId?: number;
  private localRefs = new Map<number, { parent: number; child: number }>();
  private watchpoints: Watchpoint[] = [];
  private syncInProgress = false;
  private watch?: WatchClient;
  private readonly viewport = new Set<number>();
  private readonly observer =
    typeof IntersectionObserver === "undefined"
      ? null
      : new IntersectionObserver(
          (entries) => {
            for (const e of entries) {
              const id = Number((e.target as HTMLElement).dataset.id);
              if (e.isIntersecting) this.viewport.add(id);
              else this.viewport.delete(id);
            }
          },
          { rootMargin: "64px" },
        );

  observeRow(element: HTMLElement, id: number) {
    this.observer?.observe(element);
    return () => {
      this.observer?.unobserve(element);
      this.viewport.delete(id);
    };
  }
  private needsResync = false;
  private resyncing = false;
  private nextOfflineId = -1;
  private errTimer?: number;
  private readonly cleanups: Array<() => void> = [];

  constructor(
    private readonly client: Client,
    private readonly isVisible: () => boolean,
    getWorkspace: () => string | null,
    private readonly onPlotAdded?: () => void,
  ) {
    this.workspace =
      getWorkspace()?.trim() ||
      new URLSearchParams(window.location.search).get("workspace")?.trim() ||
      null;
    this.prefs = loadPrefs(this.workspace);
    this.columns.value = this.prefs.columns;
    this.widths.value = this.prefs.widths;

    for (const s of this.prefs.watches) {
      const row = this.makeOffline(s.expr, s.rateHz, 0, null);
      this.nodes.set(row.id, row);
      this.rootIds.push(row.id);
    }
    this.syncRows();

    const setOffline = (reason?: string) => {
      this.watch?.reset();
      this.clearDebugRows();
      this.connected.value = false;
      this.runState.value = "disconnected";
      this.markAllStale(reason);
    };
    this.cleanups.push(
      client.subscribeIdentityError((msg) => {
        this.connected.value = false;
        this.runState.value = "disconnected";
        this.showError(msg);
      }),
      client.subscribeConnection((ok) => this.handleConn(ok)),
      client.subscribeDisconnected((note) => this.watch && setOffline(note.reason)),
      subscribeHostCommands((msg) => {
        if (msg.type === "haltd:watch-add") void this.add(msg.expr, Boolean(msg.reveal));
        else if (msg.type === "haltd:watch-focus")
          this.focusAddSeq.value = this.focusAddSeq.peek() + 1;
        else if (msg.type === "haltd:watch-columns") {
          this.setColumns(
            msg.columns.filter((c): c is WatchColumnKey =>
              (ALL_OPTIONAL_COLUMNS as readonly string[]).includes(c),
            ),
          );
        } else if (msg.type === "haltd:watch-frame") {
          this.frameId = msg.frameId;
          this.threadId = msg.threadId;
          this.localsKey = "";
          this.localsRevision++;
          void this.syncStatus();
        } else if (msg.type === "haltd:refresh") void this.syncStatus();
        else if (msg.type === "haltd:set-workspace" && msg.workspace) {
          this.workspace = msg.workspace;
          void this.syncStatus();
        }
      }),
    );

    const syncPrefs = (event: StorageEvent) => {
      if (event.key === prefsKey(this.workspace)) this.applySharedPrefs(loadPrefs(this.workspace));
    };
    window.addEventListener("storage", syncPrefs);
    this.cleanups.push(() => window.removeEventListener("storage", syncPrefs));
    if (client.isConnected) this.handleConn(true);
    const timer = window.setInterval(
      () => this.watch && this.isVisible() && void this.syncStatus(),
      1000,
    );
    this.cleanups.push(() => window.clearInterval(timer));
  }

  dispose(): void {
    this.observer?.disconnect();
    this.watch?.reset();
    for (const fn of this.cleanups) fn();
  }

  private get liveWatch() {
    return this.connected.peek() ? this.watch : undefined;
  }
  private wsParam = () => (this.workspace ? { workspace: this.workspace } : {});
  private watchCall = <T>(method: string, params: object = {}): Promise<T> =>
    this.watch
      ? this.watch.dispatch<T>(method, params)
      : Promise.reject(new Error("Not connected"));
  private guard = (fn: () => Promise<void>) => void fn().catch((err) => this.showError(err));
  private commit = () => {
    this.savePrefs();
    this.syncRows();
  };

  private showError(err: unknown): void {
    this.errorMsg.value = err instanceof Error ? err.message : String(err);
    if (this.errTimer !== undefined) window.clearTimeout(this.errTimer);
    this.errTimer = window.setTimeout(() => {
      this.errorMsg.value = null;
    }, 4000);
  }

  private savePrefs(): void {
    this.prefs.watches = this.rootIds
      .map((id) => this.nodes.get(id))
      .filter((n): n is WatchRowNode => Boolean(n))
      .map(({ expr, rateHz }) => ({ expr, rateHz }));
    try {
      localStorage.setItem(prefsKey(this.workspace), JSON.stringify(this.prefs));
    } catch {}
  }

  private applySharedPrefs(next: SavedPrefs) {
    const changed = JSON.stringify(next.watches) !== JSON.stringify(this.prefs.watches);
    Object.assign(this.prefs, next);
    this.columns.value = next.columns;
    this.widths.value = next.widths;
    if (changed) {
      const existing = new Map(this.rootIds.map((id) => [this.nodes.get(id)?.expr, id]));
      this.rootIds = next.watches.map(({ expr, rateHz }) => {
        const id = existing.get(expr);
        const row =
          id === undefined ? this.makeOffline(expr, rateHz, 0, null) : this.nodes.get(id)!;
        existing.delete(expr);
        row.rateHz = rateHz;
        this.nodes.set(row.id, row);
        return row.id;
      });
      for (const id of existing.values()) {
        forgetDescendants(id, this.children, (child) => this.nodes.delete(child));
        this.nodes.delete(id);
      }
      this.needsResync = true;
      void this.syncStatus();
    }
    for (const row of this.nodes.values()) row.format = next.formats[row.key] ?? "default";
    this.syncRows();
  }

  private makeRow(info: WatchInfo, depth: number) {
    return makeWatchRow(
      info,
      depth,
      this.prefs.formats[info.expr] ?? "default",
      this.watchpointFor(info),
    );
  }

  private makeOffline(
    expr: string,
    rateHz: number,
    depth: number,
    parent: number | null,
    inspected?: OfflineNode | null,
    error: string | null = null,
  ) {
    return this.makeRow(
      offlineWatchInfo(this.nextOfflineId--, expr, rateHz, parent, inspected, error),
      depth,
    );
  }

  private syncRows(): void {
    const rows: WatchRowNode[] = [];
    const roots = this.nodes.has(LOCALS_ID) ? [LOCALS_ID, ...this.rootIds] : this.rootIds;
    visitWatchTree(roots, this.nodes, this.children, "visible", (n) => rows.push(n));
    const keep = new Set<number>();
    batch(() => {
      for (const r of rows) {
        keep.add(r.id);
        const cur = this.rowSigs.get(r.id);
        if (cur) cur.row.value = { ...r };
        else this.rowSigs.set(r.id, { row: signal({ ...r }), freshPulse: signal(0) });
      }
      for (const id of this.rowSigs.keys()) if (!keep.has(id)) this.rowSigs.delete(id);
      this.rowOrder.value = rows.map((r) => r.id);
    });
  }

  private markAllStale(error?: string): void {
    this.needsResync = this.rootIds.length > 0;
    for (const row of this.nodes.values()) {
      Object.assign(row, {
        value: "—",
        rawHex: null,
        origin: undefined,
        tuning: undefined,
        stale: true,
        writable: false,
        ...(error !== undefined ? { error } : {}),
      });
    }
    this.syncRows();
  }

  private inspectOffline = (expr: string, depth = 1): Promise<OfflineNode | null> =>
    this.client.isConnected
      ? this.client
          .call<{ node?: OfflineNode }>("symbols.inspect", { ...this.wsParam(), expr, depth })
          .then(
            (r) => r.node ?? null,
            () => null,
          )
      : Promise.resolve(null);

  private ready = Promise.resolve();
  private handleConn(ok: boolean): void {
    if (ok) {
      this.watch ??= new WatchClient(
        this.client,
        (vals) => this.onWatchValues(vals),
        `web-${crypto.randomUUID()}`,
        this.isVisible,
        pairedFor,
        (id) => !this.observer || this.viewport.has(id),
      );
      if (this.rootIds.length) this.needsResync = true;
      this.ready = this.syncStatus();
    } else {
      this.clearDebugRows();
      this.watch?.reset();
      this.watch = undefined;
      this.connected.value = false;
      this.runState.value = "disconnected";
      this.markAllStale();
    }
  }

  private onWatchValues(values: WatchValue[]): void {
    const now = Date.now();
    batch(() => {
      for (const v of values) {
        const row = this.nodes.get(v.id);
        if (!row) continue;
        const changed = row.value !== v.value || row.rawHex !== v.rawHex || row.error !== v.error;
        if (row.value !== v.value || row.rawHex !== v.rawHex) {
          row.prevValue = row.value;
          row.prevRawHex = row.rawHex;
          row.lastChangedAtMs = now;
        }
        Object.assign(row, v, {
          watchpoint: this.watchpointFor({ address: v.address, size: row.size }),
          elapsedMs: row.lastChangedAtMs !== null ? 0 : null,
          changedOnStop: changed && this.runState.peek() === "halted",
        });
        const sig = this.rowSigs.get(v.id);
        if (sig) {
          sig.row.value = { ...row };
          if (changed) sig.freshPulse.value = sig.freshPulse.peek() + 1;
        }
      }
    });
  }

  private async resyncLive(): Promise<void> {
    const cur = this.liveWatch;
    if (!cur || this.resyncing) return;
    const saved = this.rootIds
      .map((id) => this.nodes.get(id))
      .filter((n): n is WatchRowNode => Boolean(n))
      .map(({ expr, rateHz }) => ({ expr, rateHz }));
    if (!saved.length) {
      cur.reset();
      this.needsResync = false;
      return;
    }
    const expanded = new Set(
      [...this.nodes.values()].filter((r) => !r.rowKind && r.expanded).map((r) => r.expr),
    );
    this.resyncing = true;
    try {
      const rows = await cur.restore(saved);
      if (this.liveWatch !== cur) return;
      this.clearLocals();
      this.nodes.clear();
      this.children.clear();
      this.rootIds = rows.map((info, index) => {
        const { expr, rateHz } = saved[index];
        const row =
          info instanceof Error
            ? this.makeOffline(expr, rateHz, 0, null, null, info.message)
            : this.makeRow(info, 0);
        this.nodes.set(row.id, row);
        return row.id;
      });
      this.needsResync = false;
      this.syncRows();
      const pending = [...this.rootIds];
      while (pending.length && expanded.size && this.liveWatch === cur) {
        const id = pending.shift()!;
        const parent = this.nodes.get(id);
        if (parent?.expandable && expanded.delete(parent.expr)) {
          await this.expandRow(id).catch(() => undefined);
          pending.push(...(this.children.get(id) ?? []));
        }
      }
    } finally {
      this.resyncing = false;
    }
  }

  async syncStatus(): Promise<void> {
    if (!this.client.isConnected || this.syncInProgress) return;
    this.syncInProgress = true;
    try {
      const st = await this.client.call<{
        connected?: boolean;
        halted?: boolean;
        workspace?: string;
        stopId?: number;
        broker?: OperatorBinding;
      }>("session.status");
      if (!this.workspace && st.workspace) this.workspace = st.workspace;
      const prev = this.connected.peek();
      const ok = Boolean(st.connected);
      this.connected.value = ok;
      this.runState.value = !ok ? "disconnected" : st.halted ? "halted" : "running";
      if (!this.watch) return;
      if (ok && st.stopId && this.stopId !== st.stopId) {
        this.watch.invalidateReads();
        void this.watch.poll();
      }
      this.stopId = st.stopId ?? undefined;
      const paired = operator.peek();
      const binding =
        ok &&
        paired &&
        paired.sessionId === st.broker?.sessionId &&
        paired.generation === st.broker.generation &&
        paired.firmwareDigest === st.broker.firmwareDigest
          ? paired
          : undefined;
      if (!ok || !binding) this.clearDebugRows();
      const initial = new URLSearchParams(location.search).get("expr");
      if (initial && !this.nodes.size) await this.add(initial, false);
      if (!ok) {
        if (prev) {
          this.watch.reset();
          this.markAllStale();
        }
        let changed = false;
        for (const id of [...this.rootIds]) {
          const row = this.nodes.get(id);
          if (!row || row.id > 0) continue;
          const hit = await this.inspectOffline(row.expr, 1);
          if (hit) {
            const { children: _c, expr: _e, ...meta } = hit;
            Object.assign(row, meta, { error: null });
            changed = true;
          }
        }
        if (changed) this.syncRows();
      } else if (this.needsResync || (!prev && this.rootIds.length > 0)) {
        await this.resyncLive();
      }
      if (binding) {
        const stopId = this.stopId;
        await this.refreshDebugRows(binding, stopId);
      }
    } catch {
      this.connected.value = false;
      this.runState.value = "disconnected";
    } finally {
      this.syncInProgress = false;
    }
  }

  private watchpointFor(row: { address: string | null; size: number | null }) {
    return row.address
      ? (this.watchpoints.find(
          (wp) => Number(wp.address) === Number(row.address) && wp.size === row.size,
        )?.access ?? null)
      : null;
  }

  private setWatchpoints(items: Watchpoint[]) {
    this.watchpoints = items;
    batch(() => {
      for (const row of this.nodes.values()) {
        if (row.rowKind) continue;
        const next = this.watchpointFor(row);
        if (row.watchpoint === next) continue;
        row.watchpoint = next;
        const entry = this.rowSigs.get(row.id);
        if (entry) entry.row.value = { ...row };
      }
    });
  }

  private clearLocals() {
    this.localsRevision++;
    this.localsKey = "";
    this.localBinding = undefined;
    this.localRefs.clear();
    forgetDescendants(LOCALS_ID, this.children, (id) => this.nodes.delete(id));
    if (this.nodes.delete(LOCALS_ID)) this.syncRows();
  }

  private clearDebugRows() {
    this.clearLocals();
    if (this.watchpoints.length) this.setWatchpoints([]);
  }

  private async refreshDebugRows(binding: OperatorBinding, stopId?: number) {
    if (stopId == null || this.localBinding?.stopId !== stopId) this.clearLocals();
    const revision = this.localsRevision;
    const marks = await this.client
      .call<{ watchpoints: Watchpoint[] }>("debug.watchpoint", binding)
      .catch(() => null);
    if (operator.peek() !== binding || revision !== this.localsRevision) return;
    if (marks) this.setWatchpoints(marks.watchpoints);
    if (stopId == null) return;
    const key = `${binding.generation}:${stopId}:${this.frameId ?? ""}:${this.threadId ?? ""}`;
    if (this.localsKey === key) return;
    const scope = await this.client
      .call<LocalScope>("debug.locals", {
        ...binding,
        stopId,
        frameId: this.frameId,
        threadId: this.threadId,
      })
      .catch(() => null);
    if (!scope || revision !== this.localsRevision || operator.peek() !== binding) return;
    this.clearLocals();
    this.localBinding = { ...binding, stopId };
    this.localsKey = key;
    const group = this.makeOffline("Locals", 0, 0, null);
    Object.assign(group, {
      id: LOCALS_ID,
      rowKind: "localsGroup",
      expanded: true,
      expandable: scope.variables.length > 0,
    });
    this.nodes.set(group.id, group);
    this.loadLocals(group, scope);
    this.syncRows();
  }

  private loadLocals(parent: WatchRowNode, scope: LocalScope) {
    forgetDescendants(parent.id, this.children, (id) => {
      this.nodes.delete(id);
      this.localRefs.delete(id);
    });
    this.children.set(
      parent.id,
      scope.variables.map((local) => {
        const row = this.makeRow(
          localWatchInfo(this.nextOfflineId--, parent.id, local),
          parent.depth + 1,
        );
        row.rowKind = "local";
        this.nodes.set(row.id, row);
        this.localRefs.set(row.id, {
          parent: scope.variablesReference,
          child: local.variablesReference,
        });
        return row.id;
      }),
    );
  }

  pinLocal = (id: number) =>
    this.guard(async () => {
      const row = this.nodes.get(id);
      if (row?.rowKind !== "local") return;
      const pin = await localPin(this.client, row, this.wsParam());
      if (this.nodes.get(id) !== row) return;
      this.add(pin.expr, true);
      if (pin.stackAddress)
        this.showError("Pinned address is valid only while this stack frame is active");
    });

  add = (expr: string, reveal = false) =>
    this.guard(async () => {
      await this.ready;
      const clean = expr.trim();
      if (!clean) return;
      const existing = this.rootIds.find((id) => this.nodes.get(id)?.expr === clean);
      if (existing !== undefined) {
        if (reveal) this.flashRow(existing);
        return;
      }
      const row = this.liveWatch
        ? this.makeRow(await this.watchCall<WatchInfo>("watch.add", { expr: clean }), 0)
        : this.makeOffline(
            clean,
            DEFAULT_WATCH_RATE_HZ,
            0,
            null,
            await this.inspectOffline(clean, 1),
          );
      this.nodes.set(row.id, row);
      if (!this.rootIds.includes(row.id)) this.rootIds.push(row.id);
      this.commit();
      if (reveal) this.flashRow(row.id);
    });

  private flashRow(id: number): void {
    this.revealId.value = id;
    window.setTimeout(() => {
      if (this.revealId.peek() === id) this.revealId.value = null;
    }, 950);
  }

  modify = (id: number, expr: string) =>
    this.guard(async () => {
      forgetDescendants(id, this.children, (c) => this.nodes.delete(c));
      const rateHz = this.nodes.get(id)?.rateHz ?? DEFAULT_WATCH_RATE_HZ;
      const row = this.liveWatch
        ? this.makeRow(
            id <= 0
              ? await this.watchCall<WatchInfo>("watch.add", { expr, rateHz })
              : await this.watchCall<WatchInfo>("watch.modify", { id, expr }),
            0,
          )
        : this.makeOffline(expr, rateHz, 0, null, await this.inspectOffline(expr, 1));
      if (row.id !== id) this.nodes.delete(id);
      this.nodes.set(row.id, row);
      this.rootIds = this.rootIds.map((r) => (r === id ? row.id : r));
      this.commit();
    });

  remove = (ids: number[]) =>
    this.guard(async () => {
      for (const id of ids) {
        if (id > 0 && this.liveWatch) await this.watchCall("watch.remove", { id });
        forgetDescendants(id, this.children, (c) => this.nodes.delete(c));
        this.nodes.delete(id);
        this.rootIds = this.rootIds.filter((r) => r !== id);
      }
      this.commit();
    });

  write = (id: number, value: string) =>
    this.guard(async () => {
      const local = this.localRefs.get(id);
      const binding = this.localBinding;
      const row = this.nodes.get(id);
      if (!local) {
        await this.watchCall("watch.write", { id, value });
      } else if (binding && row) {
        const result = await this.client.call<{ value: string; haltdRawHex?: string }>(
          "debug.setLocal",
          {
            ...binding,
            variablesReference: local.parent,
            name: row.name,
            value,
          },
        );
        if (this.localBinding !== binding || this.nodes.get(id) !== row) return;
        row.value = result.value;
        row.rawHex = result.haltdRawHex ?? null;
        const entry = this.rowSigs.get(id);
        if (entry) entry.row.value = { ...row };
      }
    });

  expand = (id: number) => this.guard(() => this.expandRow(id));

  private async expandRow(id: number) {
    const parent = this.nodes.get(id);
    if (!parent) return;
    if (parent.rowKind) {
      const local = this.localRefs.get(id);
      const binding = this.localBinding;
      if (local?.child && binding) {
        const scope = await this.client.call<LocalScope>("debug.locals", {
          ...binding,
          variablesReference: local.child,
        });
        if (this.localBinding !== binding || this.nodes.get(id) !== parent) return;
        this.loadLocals(parent, scope);
      }
      parent.expanded = true;
      this.syncRows();
      return;
    }
    const kids =
      this.liveWatch && id > 0
        ? (await this.watchCall<WatchInfo[]>("watch.expand", { id })).map((k) =>
            this.makeRow(k, parent.depth + 1),
          )
        : ((await this.inspectOffline(parent.expr, 2))?.children ?? []).map((c) =>
            this.makeOffline(c.expr, parent.rateHz, parent.depth + 1, parent.id, c),
          );
    if (this.nodes.get(id) !== parent) return;
    parent.expanded = true;
    forgetDescendants(id, this.children, (child) => this.nodes.delete(child));
    for (const kr of kids) this.nodes.set(kr.id, kr);
    this.children.set(
      id,
      kids.map((k) => k.id),
    );
    this.syncRows();
  }

  collapse = (id: number) =>
    this.guard(async () => {
      const parent = this.nodes.get(id);
      if (!parent) return;
      if (this.liveWatch && id > 0) await this.watchCall("watch.collapse", { id });
      if (id !== LOCALS_ID)
        forgetDescendants(id, this.children, (c) => {
          this.nodes.delete(c);
          this.localRefs.delete(c);
        });
      parent.expanded = false;
      this.syncRows();
    });

  setRate = (ids: number[], rateHz: number) =>
    this.guard(async () => {
      for (const id of ids) {
        if (id > 0 && this.liveWatch) await this.watchCall("watch.setRate", { id, rateHz });
        visitWatchTree([id], this.nodes, this.children, "all", (r) => {
          r.rateHz = rateHz;
        });
      }
      this.commit();
    });

  setFormat = (id: number, format: WatchFormat) => {
    const row = this.nodes.get(id);
    if (!row) return;
    row.format = format;
    this.prefs.formats[row.key] = format;
    this.savePrefs();
    const sig = this.rowSigs.get(id);
    if (sig) sig.row.value = { ...row };
  };

  reorder = (ids: number[]) => {
    this.rootIds = reorderWatchRoots(this.rootIds, ids);
    this.commit();
  };

  setColumns = (cols: WatchColumnKey[]) => {
    this.prefs.columns = cols;
    this.columns.value = cols;
    this.savePrefs();
  };

  setWidths = (widths: ColumnWidths) => {
    this.prefs.widths = widths;
    this.widths.value = widths;
    this.savePrefs();
  };

  complete = async (query: string): Promise<SymbolCompletionItem[]> =>
    (
      await this.client.call<{ items?: SymbolCompletionItem[] }>(
        this.connected.peek() ? "symbols.complete" : "symbols.list",
        this.connected.peek()
          ? { query, limit: 25, ...this.wsParam() }
          : { ...this.wsParam(), ...(query.trim() ? { filter: query.trim() } : {}), limit: 25 },
      )
    ).items ?? [];

  addToTimeline = (exprs: string[]) =>
    this.guard(async () => {
      if (!this.isStandalone) return void runHostAction("addToTimeline", { exprs });
      await appendEditorSignals(this.client, exprs, this.workspace, this.connected.peek());
      this.onPlotAdded?.();
    });

  viewMemory = (address: string, name: string) => runHostAction("viewMemory", { address, name });
  toggleWatchpoint = (id: number, access: WatchpointAccess | null) =>
    this.guard(async () => {
      const row = this.nodes.get(id);
      if (!row?.address) return;
      const binding = operator.peek();
      if (binding) {
        const result = await this.client.call<{ watchpoints: Watchpoint[] }>("debug.watchpoint", {
          ...binding,
          action: access == null ? "remove" : "set",
          address: row.address,
          size: row.size,
          access,
          expression: row.expr,
        });
        if (operator.peek() === binding) this.setWatchpoints(result.watchpoints);
      } else {
        if (this.isStandalone) throw new Error("Pair with the active debugger to set a watchpoint");
        runHostAction("toggleWatchpoint", {
          id,
          access,
          address: row.address,
          size: row.size,
          expr: row.expr,
        });
      }
    });
  copy = (text: string) => void navigator.clipboard?.writeText(text);
  popOut = () => runHostAction("popOutLiveWatch");
  dockToPanel = () => runHostAction("dockLiveWatch");
}
