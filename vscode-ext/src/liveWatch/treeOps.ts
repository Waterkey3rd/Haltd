import * as vscode from "vscode";
import type { DataClient, WatchInfo } from "../dataClient";
import type { OfflineSymbolResolver } from "../offlineSymbols";
import type {
  TargetRunState,
  WatchFormat,
  WatchpointAccess,
  WatchRowKind,
  WatchRowNode,
} from "../shared/liveWatchProtocol";
import type { LiveWatchLocalsManager } from "./localsSync";
import type { OfflineTreeManager } from "./offlineTree";
import type { LiveWatchSurfaces } from "./surfaces";
import { DEBUG_TYPE, type InternalNode, isLocalId, type WatchpointEntry } from "./types";

export interface WatchTreeHost {
  readonly client: DataClient;
  readonly offlineSymbols?: OfflineSymbolResolver;
  readonly nodes: Map<number, InternalNode>;
  readonly children: Map<number, number[]>;
  readonly expandedKeys: Set<string>;
  readonly formats: Map<string, WatchFormat>;
  readonly watchpointsByAddr: Map<string, WatchpointAccess>;
  readonly dirty: Set<number>;
  readonly surfaces: LiveWatchSurfaces;
  readonly offlineTree: OfflineTreeManager;
  readonly locals: LiveWatchLocalsManager;
  getRootIds(): number[];
  setRootIds(next: number[]): void;
  getRunState(): TargetRunState;
  setRunStateRunningFromDisconnected(): void;
  isOfflineDirty(): boolean;
  setOfflineDirty(dirty: boolean): void;
  isTargetLive(): boolean;
  toRow(node: InternalNode, now: number, rowKind?: WatchRowKind, stale?: boolean): WatchRowNode;
  orderedRows(): WatchRowNode[];
  saveState(): void;
  sendSnapshot(webview?: vscode.Webview): void;
}

export class WatchTreeOps {
  private activeSync: Promise<void> | undefined;
  private syncPending = false;

  constructor(private readonly host: WatchTreeHost) {}

  async syncWatchpoints(): Promise<void> {
    const session = vscode.debug.activeDebugSession;
    if (!session || session.type !== DEBUG_TYPE) {
      return;
    }
    try {
      const reply = (await session.customRequest("haltd/watchpoint", { action: "list" })) as {
        watchpoints?: WatchpointEntry[];
      };
      this.host.watchpointsByAddr.clear();
      for (const wp of reply.watchpoints ?? []) {
        this.host.watchpointsByAddr.set(wp.address.toLowerCase(), wp.access);
      }
      this.host.surfaces.broadcastVisible({
        type: "metaPatch",
        rows: this.host.orderedRows().filter((r) => r.address !== null),
        runState: this.host.getRunState(),
        connected: this.host.isTargetLive(),
      });
    } catch {
      // Ignore if session is busy or ending
    }
  }

  async sync(): Promise<void> {
    if (!this.host.isTargetLive()) {
      return;
    }
    if (this.activeSync) {
      this.syncPending = true;
      await this.activeSync;
      return;
    }
    const run = (async () => {
      do {
        this.syncPending = false;
        if (!this.host.isTargetLive()) {
          break;
        }
        await this.syncOnce();
      } while (this.syncPending && this.host.isTargetLive());
    })();
    this.activeSync = run;
    try {
      await run;
    } finally {
      if (this.activeSync === run) {
        this.activeSync = undefined;
      }
    }
  }

  private async syncOnce(): Promise<void> {
    if (!this.host.isTargetLive()) {
      return;
    }
    const localRoots = this.host
      .getRootIds()
      .map((id) => this.host.nodes.get(id))
      .filter((n): n is InternalNode => Boolean(n))
      .map((n) => ({ expr: n.info.expr, rateHz: n.info.rateHz }));

    const previewUnresolved: Array<{ expr: string; rateHz: number; error: string }> = [];
    if (this.host.client.channel === "preview") {
      // A rebind invalidates all authorizations and addresses. Re-resolve
      // expressions, never copy prior RAM addresses into the new generation.
      const watch = this.host.client.previewWatch;
      if (!watch) return;
      watch.reset();
      for (const saved of localRoots) {
        if (watch !== this.host.client.previewWatch || !this.host.isTargetLive()) return;
        try {
          await watch.dispatch("watch.add", saved);
        } catch (err) {
          if (watch !== this.host.client.previewWatch || !this.host.isTargetLive()) return;
          previewUnresolved.push({
            ...saved,
            error: err instanceof Error ? err.message : String(err),
          });
        }
      }
      if (watch !== this.host.client.previewWatch || !this.host.isTargetLive()) return;
      this.host.setOfflineDirty(false);
    }
    let list = await this.host.client.watchCall<WatchInfo[]>("watch.list");
    if (this.host.isOfflineDirty()) {
      const wanted = new Set(localRoots.map((r) => r.expr));
      for (const existing of list) {
        if (existing.parent === null && !wanted.has(existing.expr)) {
          await this.host.client
            .watchCall("watch.remove", { id: existing.id })
            .catch(() => undefined);
        }
      }
      const existingByExpr = new Map(list.filter((i) => i.parent === null).map((i) => [i.expr, i]));
      for (const saved of localRoots) {
        const current = existingByExpr.get(saved.expr);
        if (!current) {
          await this.host.client
            .watchCall("watch.add", { expr: saved.expr, rateHz: saved.rateHz })
            .catch(() => undefined);
        } else if (current.rateHz !== saved.rateHz) {
          await this.host.client
            .watchCall("watch.setRate", { id: current.id, rateHz: saved.rateHz })
            .catch(() => undefined);
        }
      }
      this.host.setOfflineDirty(false);
      list = await this.host.client.watchCall<WatchInfo[]>("watch.list");
    } else if (list.length === 0 && localRoots.length > 0 && previewUnresolved.length === 0) {
      for (const saved of localRoots) {
        await this.host.client
          .watchCall("watch.add", { expr: saved.expr, rateHz: saved.rateHz })
          .catch(() => undefined);
      }
      list = await this.host.client.watchCall<WatchInfo[]>("watch.list");
    }

    const orderHint = new Map<string, number>();
    localRoots.forEach((item, idx) => orderHint.set(item.expr, idx));

    this.host.nodes.clear();
    this.host.children.clear();
    this.host.dirty.clear();

    const roots = list.filter((item) => item.parent === null);
    roots.sort((a, b) => {
      const ia = orderHint.get(a.expr);
      const ib = orderHint.get(b.expr);
      if (ia !== undefined && ib !== undefined) {
        return ia - ib;
      }
      if (ia !== undefined) {
        return -1;
      }
      if (ib !== undefined) {
        return 1;
      }
      return a.id - b.id;
    });

    const nextRootIds: number[] = [];
    for (const info of roots) {
      const node: InternalNode = {
        info,
        key: info.expr,
        depth: 0,
        expanded: false,
        format: this.host.formats.get(info.expr) ?? "default",
        prevValue: null,
        prevRawHex: null,
        lastChangedAtMs: null,
        changedOnStop: false,
      };
      this.host.nodes.set(info.id, node);
      nextRootIds.push(info.id);
    }
    this.host.setRootIds(nextRootIds);
    for (const item of previewUnresolved) {
      const placeholder = this.host.offlineTree.createOfflineRoot(item.expr, item.rateHz);
      placeholder.info.error = item.error;
    }
    if (previewUnresolved.length > 0) {
      const sortedIds = [...this.host.getRootIds()].sort((a, b) => {
        const ea = this.host.nodes.get(a)?.info.expr ?? "";
        const eb = this.host.nodes.get(b)?.info.expr ?? "";
        const ia = orderHint.get(ea) ?? Number.MAX_SAFE_INTEGER;
        const ib = orderHint.get(eb) ?? Number.MAX_SAFE_INTEGER;
        return ia - ib;
      });
      this.host.setRootIds(sortedIds);
    }

    // Re-expand any nodes that were open before reload/rebind.
    const toExpand = [...nextRootIds];
    while (toExpand.length > 0) {
      const id = toExpand.shift()!;
      const node = this.host.nodes.get(id);
      if (!node || !node.info.expandable || !this.host.expandedKeys.has(node.key)) {
        continue;
      }
      try {
        const members = await this.host.client.watchCall<WatchInfo[]>("watch.expand", { id });
        node.expanded = true;
        const childIds: number[] = [];
        for (const member of members) {
          const key = `${node.key}/${member.name}`;
          const childNode: InternalNode = {
            info: member,
            key,
            depth: node.depth + 1,
            expanded: false,
            format: this.host.formats.get(key) ?? "default",
            prevValue: null,
            prevRawHex: null,
            lastChangedAtMs: null,
            changedOnStop: false,
          };
          this.host.nodes.set(member.id, childNode);
          childIds.push(member.id);
          if (member.expandable && this.host.expandedKeys.has(key)) {
            toExpand.push(member.id);
          }
        }
        this.host.children.set(id, childIds);
      } catch {
        // Ignore nodes whose members can no longer be expanded
      }
    }

    this.host.setRunStateRunningFromDisconnected();
    this.host.sendSnapshot();
    void this.syncWatchpoints();
  }

  async add(expr: string, reveal = false): Promise<WatchRowNode> {
    const trimmed = expr.trim();
    const existingId = this.host
      .getRootIds()
      .find((id) => this.host.nodes.get(id)?.info.expr === trimmed);
    if (existingId !== undefined) {
      const existing = this.host.nodes.get(existingId)!;
      if (reveal) {
        await this.host.surfaces.revealSurfaceAndRow(existingId);
      }
      return this.host.toRow(existing, Date.now());
    }

    let node: InternalNode;
    if (this.host.isTargetLive()) {
      const info = await this.host.client.watchCall<WatchInfo>("watch.add", { expr: trimmed });
      node = {
        info,
        key: info.expr,
        depth: 0,
        expanded: false,
        format: this.host.formats.get(info.expr) ?? "default",
        prevValue: null,
        prevRawHex: null,
        lastChangedAtMs: null,
        changedOnStop: false,
      };
      this.host.nodes.set(info.id, node);
      this.host.setRootIds([...this.host.getRootIds(), info.id]);
    } else {
      this.host.setOfflineDirty(true);
      node = this.host.offlineTree.createOfflineRoot(trimmed, 5);
      await this.host.offlineTree.inspectOfflineSubtree(node, true);
    }

    this.host.saveState();
    this.host.sendSnapshot();
    if (reveal) {
      await this.host.surfaces.revealSurfaceAndRow(node.info.id);
    }
    return this.host.toRow(node, Date.now());
  }

  async modify(id: number, newExpr: string): Promise<void> {
    const trimmed = newExpr.trim();
    const node = this.host.nodes.get(id);
    if (!node || node.info.parent !== null) {
      return;
    }
    if (!trimmed) {
      await this.removeIds([id]);
      return;
    }
    if (trimmed === node.info.expr) {
      return;
    }
    this.forgetDescendants(id);
    this.host.expandedKeys.delete(node.key);
    if (this.host.isTargetLive() && id > 0) {
      const info = await this.host.client.watchCall<WatchInfo>("watch.modify", {
        id,
        expr: trimmed,
      });
      node.info = info;
      node.key = info.expr;
      node.expanded = false;
      node.format = this.host.formats.get(info.expr) ?? "default";
      node.prevValue = null;
      node.prevRawHex = null;
      node.lastChangedAtMs = null;
      node.changedOnStop = false;
    } else if (this.host.isTargetLive() && id <= 0) {
      // Unresolved preview placeholder edited into a valid expression while live:
      // promote it directly into a live watch so it immediately starts polling.
      const info = await this.host.client.watchCall<WatchInfo>("watch.add", {
        expr: trimmed,
        rateHz: node.info.rateHz,
      });
      const promoted: InternalNode = {
        info,
        key: info.expr,
        depth: 0,
        expanded: false,
        format: this.host.formats.get(info.expr) ?? "default",
        prevValue: null,
        prevRawHex: null,
        lastChangedAtMs: null,
        changedOnStop: false,
      };
      this.host.nodes.delete(id);
      this.host.dirty.delete(id);
      this.host.nodes.set(info.id, promoted);
      this.host.setRootIds(
        this.host.getRootIds().map((rootId) => (rootId === id ? info.id : rootId)),
      );
    } else {
      this.host.setOfflineDirty(true);
      node.info.expr = trimmed;
      node.info.name = trimmed;
      node.key = trimmed;
      node.expanded = false;
      await this.host.offlineTree.inspectOfflineSubtree(node, true);
    }
    this.host.saveState();
    this.host.sendSnapshot();
  }

  forgetDescendants(id: number): void {
    for (const childId of this.host.children.get(id) ?? []) {
      this.forgetDescendants(childId);
      this.host.nodes.delete(childId);
      this.host.dirty.delete(childId);
    }
    this.host.children.delete(id);
  }

  async removeIds(ids: number[]): Promise<void> {
    const idSet = new Set(ids);
    const rootsToRemove = ids.filter((id) => {
      const node = this.host.nodes.get(id);
      return node && (node.info.parent === null || !idSet.has(node.info.parent));
    });
    for (const id of rootsToRemove) {
      const node = this.host.nodes.get(id);
      if (!node) {
        continue;
      }
      if (this.host.isTargetLive() && id > 0) {
        await this.host.client.watchCall("watch.remove", { id }).catch(() => undefined);
      } else {
        this.host.setOfflineDirty(true);
      }
      this.forgetDescendants(id);
      this.host.nodes.delete(id);
      this.host.dirty.delete(id);
      if (node.info.parent === null) {
        this.host.setRootIds(this.host.getRootIds().filter((rootId) => rootId !== id));
      } else {
        const siblings = this.host.children.get(node.info.parent) ?? [];
        this.host.children.set(
          node.info.parent,
          siblings.filter((siblingId) => siblingId !== id),
        );
      }
    }
    this.host.saveState();
    this.host.sendSnapshot();
  }

  async expand(id: number): Promise<void> {
    if (isLocalId(id)) {
      await this.host.locals.expand(id);
      return;
    }
    const node = this.host.nodes.get(id);
    if (!node) {
      return;
    }
    if (!this.host.isTargetLive()) {
      if (!this.host.offlineSymbols || !node.info.expandable) {
        return;
      }
      this.host.expandedKeys.add(node.key);
      await this.host.offlineTree.inspectOfflineSubtree(node, false);
      this.host.sendSnapshot();
      return;
    }
    if (id <= 0) {
      return;
    }
    this.forgetDescendants(id);
    const members = await this.host.client.watchCall<WatchInfo[]>("watch.expand", { id });
    node.expanded = true;
    this.host.expandedKeys.add(node.key);
    const childIds: number[] = [];
    for (const member of members) {
      const key = `${node.key}/${member.name}`;
      const child: InternalNode = {
        info: member,
        key,
        depth: node.depth + 1,
        expanded: false,
        format: this.host.formats.get(key) ?? "default",
        prevValue: null,
        prevRawHex: null,
        lastChangedAtMs: null,
        changedOnStop: false,
      };
      this.host.nodes.set(member.id, child);
      childIds.push(member.id);
    }
    this.host.children.set(id, childIds);
    this.host.sendSnapshot();
  }

  async collapse(id: number): Promise<void> {
    if (isLocalId(id)) {
      this.host.locals.collapse(id);
      return;
    }
    const node = this.host.nodes.get(id);
    if (!node) {
      return;
    }
    node.expanded = false;
    this.host.expandedKeys.delete(node.key);
    this.forgetDescendants(id);
    if (this.host.isTargetLive() && id > 0) {
      await this.host.client.watchCall("watch.collapse", { id }).catch(() => undefined);
    }
    this.host.sendSnapshot();
  }

  async setRate(ids: number[], rateHz: number): Promise<void> {
    const now = Date.now();
    const updatedRows: WatchRowNode[] = [];
    for (const id of ids) {
      const node = this.host.nodes.get(id);
      if (!node) {
        continue;
      }
      if (this.host.isTargetLive() && id > 0) {
        await this.host.client.watchCall("watch.setRate", { id, rateHz });
      } else {
        this.host.setOfflineDirty(true);
      }
      const applySubtree = (currId: number) => {
        const curr = this.host.nodes.get(currId);
        if (!curr) {
          return;
        }
        curr.info.rateHz = rateHz;
        updatedRows.push(this.host.toRow(curr, now));
        for (const childId of this.host.children.get(currId) ?? []) {
          applySubtree(childId);
        }
      };
      applySubtree(id);
    }
    this.host.saveState();
    if (updatedRows.length > 0) {
      this.host.surfaces.broadcastVisible({
        type: "metaPatch",
        rows: updatedRows,
        runState: this.host.getRunState(),
        connected: this.host.isTargetLive(),
      });
    }
  }

  setFormat(id: number, format: WatchFormat): void {
    const isLocal = isLocalId(id);
    const node = isLocal ? this.host.locals.getNode(id) : this.host.nodes.get(id);
    if (!node) {
      return;
    }
    node.format = format;
    if (format === "default") {
      this.host.formats.delete(node.key);
    } else {
      this.host.formats.set(node.key, format);
    }
    this.host.saveState();
    const row = isLocal
      ? this.host.toRow(node, Date.now(), "local", this.host.locals.isStale())
      : this.host.toRow(node, Date.now());
    this.host.surfaces.broadcastVisible({
      type: "metaPatch",
      rows: [row],
      runState: this.host.getRunState(),
      connected: this.host.isTargetLive(),
    });
  }

  reorder(newRootIds: number[]): void {
    const rootIds = this.host.getRootIds();
    const valid = newRootIds.filter((id) => rootIds.includes(id));
    const remaining = rootIds.filter((id) => !valid.includes(id));
    this.host.setRootIds([...valid, ...remaining]);
    this.host.saveState();
    this.host.sendSnapshot();
  }

  async write(id: number, value: string): Promise<void> {
    if (isLocalId(id)) {
      await this.host.locals.write(id, value);
      return;
    }
    if (!this.host.isTargetLive() || id <= 0) {
      throw new Error("Debug session is not connected");
    }
    await this.host.client.watchCall("watch.write", { id, value });
  }

  async toggleWatchpoint(id: number, access: WatchpointAccess | null): Promise<void> {
    const node = this.host.nodes.get(id);
    if (!node || !node.info.address) {
      throw new Error("This watch entry has no target memory address");
    }
    const session = vscode.debug.activeDebugSession;
    if (!session || session.type !== DEBUG_TYPE) {
      throw new Error("No active Haltd debug session");
    }
    const reply = (await session.customRequest(
      "haltd/watchpoint",
      access === null
        ? { action: "remove", address: node.info.address }
        : {
            action: "set",
            address: node.info.address,
            size: node.info.size ?? 4,
            access,
            expression: node.info.expr,
          },
    )) as { watchpoints?: WatchpointEntry[] };
    this.host.watchpointsByAddr.clear();
    for (const wp of reply.watchpoints ?? []) {
      this.host.watchpointsByAddr.set(wp.address.toLowerCase(), wp.access);
    }
    this.host.surfaces.broadcastVisible({
      type: "metaPatch",
      rows: this.host.orderedRows().filter((r) => r.address !== null),
      runState: this.host.getRunState(),
      connected: this.host.isTargetLive(),
    });
  }
}
