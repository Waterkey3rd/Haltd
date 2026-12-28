import * as vscode from "vscode";
import type { DataClient, WatchValue } from "../dataClient";
import type { OfflineSymbolResolver } from "../offlineSymbols";
import {
  ALL_OPTIONAL_COLUMNS,
  type ColumnWidths,
  DEFAULT_COLUMN_WIDTHS,
  type HostToWebviewMessage,
  type SymbolCompletionItem,
  type TargetRunState,
  type WatchColumnKey,
  type WatchFormat,
  type WatchpointAccess,
  type WatchRowKind,
  type WatchRowNode,
  type WatchValuePatch,
  type WebviewToHostMessage,
} from "../shared/liveWatchProtocol";
import { LiveWatchLocalsManager } from "./localsSync";
import { openMemoryView } from "./memoryDump";
import { OfflineTreeManager } from "./offlineTree";
import {
  configuredColumns,
  freshnessMs,
  loadSavedPreferences,
  saveLiveWatchState,
} from "./stateStore";
import { LiveWatchSurfaces } from "./surfaces";
import { WatchTreeOps } from "./treeOps";
import {
  type InternalNode,
  isColumnKey,
  type LiveWatchHostActions,
  UPDATE_COALESCE_MS,
} from "./types";

/** Single source of truth for Live Watch across the bottom Panel WebviewView
 *  and the popped-out editor WebviewPanel. */
export class LiveWatchController implements vscode.WebviewViewProvider, vscode.Disposable {
  private readonly nodes = new Map<number, InternalNode>();
  private rootIds: number[] = [];
  private readonly children = new Map<number, number[]>();
  private readonly expandedKeys = new Set<string>();
  private readonly formats = new Map<string, WatchFormat>();
  private readonly watchpointsByAddr = new Map<string, WatchpointAccess>();

  private visibleColumns: WatchColumnKey[];
  private columnWidths: ColumnWidths = { ...DEFAULT_COLUMN_WIDTHS };
  private runState: TargetRunState = "disconnected";
  private offlineDirty = false;

  private isTargetLive(): boolean {
    return this.client.connected && this.runState !== "disconnected";
  }

  private readonly dirty = new Set<number>();
  private timer: NodeJS.Timeout | undefined;
  private readonly disposables: vscode.Disposable[] = [];
  private readonly surfaces: LiveWatchSurfaces;
  private readonly offlineTree: OfflineTreeManager;
  private readonly locals: LiveWatchLocalsManager;
  private readonly ops: WatchTreeOps;

  constructor(
    extensionUri: vscode.Uri,
    private readonly client: DataClient,
    private readonly actions: LiveWatchHostActions,
    private readonly offlineSymbols?: OfflineSymbolResolver,
    private readonly projectWriteDir = ".haltd",
  ) {
    this.surfaces = new LiveWatchSurfaces(extensionUri, {
      onMessage: (msg, sender) => this.handleMessage(msg, sender),
      onSurfaceVisible: (webview) => this.sendSnapshot(webview),
    });
    this.offlineTree = new OfflineTreeManager({
      offlineSymbols,
      nodes: this.nodes,
      children: this.children,
      expandedKeys: this.expandedKeys,
      formats: this.formats,
      getRootIds: () => this.rootIds,
      addRootId: (id) => this.rootIds.push(id),
      isTargetLive: () => this.isTargetLive(),
      forgetDescendants: (id) => this.ops.forgetDescendants(id),
      sendSnapshot: () => this.sendSnapshot(),
    });
    this.locals = new LiveWatchLocalsManager({
      client,
      offlineSymbols,
      formats: this.formats,
      getRunState: () => this.runState,
      toRow: (node, now, rowKind, stale) => this.toRow(node, now, rowKind, stale),
      sendSnapshot: () => this.sendSnapshot(),
      addWatch: (expr, reveal) => this.add(expr, reveal),
    });
    this.ops = new WatchTreeOps({
      client,
      offlineSymbols,
      nodes: this.nodes,
      children: this.children,
      expandedKeys: this.expandedKeys,
      formats: this.formats,
      watchpointsByAddr: this.watchpointsByAddr,
      dirty: this.dirty,
      surfaces: this.surfaces,
      offlineTree: this.offlineTree,
      locals: this.locals,
      getRootIds: () => this.rootIds,
      setRootIds: (next) => {
        this.rootIds = next;
      },
      getRunState: () => this.runState,
      setRunStateRunningFromDisconnected: () => {
        if (this.runState === "disconnected") {
          this.runState = "running";
        }
      },
      isOfflineDirty: () => this.offlineDirty,
      setOfflineDirty: (dirty) => {
        this.offlineDirty = dirty;
      },
      isTargetLive: () => this.isTargetLive(),
      toRow: (node, now, rowKind, stale) => this.toRow(node, now, rowKind, stale),
      orderedRows: () => this.orderedRows(),
      saveState: () => this.saveState(),
      sendSnapshot: (webview) => this.sendSnapshot(webview),
    });

    this.visibleColumns = configuredColumns();
    const prefs = loadSavedPreferences(this.formats, this.projectWriteDir);
    if (prefs.visibleColumns) {
      this.visibleColumns = prefs.visibleColumns;
    }
    if (prefs.columnWidths) {
      this.columnWidths = prefs.columnWidths;
    }
    for (const item of prefs.watches) {
      this.offlineTree.createOfflineRoot(item.expr, item.rateHz);
    }
    if (!this.isTargetLive() && this.rootIds.length > 0 && this.offlineSymbols) {
      void this.refreshOfflineNodes();
    }

    client.on("update", (values: WatchValue[]) => this.onUpdate(values));
    client.on("close", () => {
      if (this.runState !== "disconnected") {
        this.setRunState("disconnected");
      }
    });

    this.disposables.push(
      vscode.workspace.onDidChangeConfiguration((event) => {
        if (event.affectsConfiguration("haltd.liveWatch.columns")) {
          this.visibleColumns = configuredColumns();
          this.surfaces.broadcast({
            type: "columns",
            columns: this.visibleColumns,
            widths: this.columnWidths,
          });
        } else if (event.affectsConfiguration("haltd.liveWatch.freshnessDurationMs")) {
          this.surfaces.broadcast({
            type: "state",
            runState: this.runState,
            connected: this.isTargetLive(),
            freshnessMs: freshnessMs(),
          });
        }
      }),
    );
  }

  async refreshOfflineNodes(invalidate = false): Promise<void> {
    await this.offlineTree.refreshOfflineNodes(invalidate);
  }

  private saveState(): void {
    saveLiveWatchState({
      rootIds: this.rootIds,
      nodes: this.nodes,
      formats: this.formats,
      visibleColumns: this.visibleColumns,
      columnWidths: this.columnWidths,
      projectWriteDir: this.projectWriteDir,
    });
  }

  private toRow(
    node: InternalNode,
    now: number,
    rowKind: WatchRowKind = "watch",
    stale = false,
  ): WatchRowNode {
    const addrKey = node.info.address?.toLowerCase();
    const watchpoint =
      rowKind === "watch" && addrKey ? (this.watchpointsByAddr.get(addrKey) ?? null) : null;
    const elapsedMs =
      node.lastChangedAtMs !== null ? Math.max(0, now - node.lastChangedAtMs) : null;
    return {
      ...node.info,
      key: node.key,
      depth: node.depth,
      expanded: node.expanded,
      format: node.format,
      prevValue: node.prevValue,
      prevRawHex: node.prevRawHex,
      lastChangedAtMs: node.lastChangedAtMs,
      elapsedMs,
      changedOnStop: node.changedOnStop,
      watchpoint,
      ...(rowKind !== "watch" ? { rowKind } : {}),
      ...(stale ? { stale } : {}),
    };
  }

  private toValuePatch(node: InternalNode, now: number): WatchValuePatch {
    const elapsedMs =
      node.lastChangedAtMs !== null ? Math.max(0, now - node.lastChangedAtMs) : null;
    return {
      id: node.info.id,
      value: node.info.value,
      rawHex: node.info.rawHex,
      address: node.info.address,
      error: node.info.error,
      ...(this.client.previewWatch
        ? {
            origin: node.info.origin ?? null,
            stale: Boolean(node.info.stale),
            ageNs: node.info.ageNs ?? null,
            capturedAtNs: node.info.capturedAtNs ?? null,
            writable: node.info.writable,
            tuning: node.info.tuning ?? null,
            confirmed: node.info.confirmed ?? null,
          }
        : {}),
      prevValue: node.prevValue,
      prevRawHex: node.prevRawHex,
      lastChangedAtMs: node.lastChangedAtMs,
      elapsedMs,
      changedOnStop: node.changedOnStop,
    };
  }

  private orderedRows(): WatchRowNode[] {
    const now = Date.now();
    const out: WatchRowNode[] = [];
    this.locals.appendOrderedRows(out, now);

    const visit = (id: number) => {
      const node = this.nodes.get(id);
      if (!node) {
        return;
      }
      out.push(this.toRow(node, now));
      if (node.expanded) {
        for (const childId of this.children.get(id) ?? []) {
          visit(childId);
        }
      }
    };
    for (const rootId of this.rootIds) {
      visit(rootId);
    }
    return out;
  }

  private sendSnapshot(webview?: vscode.Webview): void {
    if (!webview && !this.surfaces.hasVisibleSurface()) {
      return;
    }
    const msg: HostToWebviewMessage = {
      type: "snapshot",
      rows: this.orderedRows(),
      columns: this.visibleColumns,
      widths: this.columnWidths,
      freshnessMs: freshnessMs(),
      runState: this.runState,
      connected: this.isTargetLive(),
    };
    if (webview) {
      this.surfaces.sendTo(webview, msg);
    } else {
      this.surfaces.broadcastVisible(msg);
    }
  }

  private onUpdate(values: WatchValue[]): void {
    const now = Date.now();
    for (const update of values) {
      const { id, value, rawHex, address, error } = update;
      const node = this.nodes.get(id);
      if (!node) {
        continue;
      }
      const changed =
        node.info.value !== value ||
        node.info.rawHex !== rawHex ||
        node.info.address !== address ||
        node.info.error !== error;
      if (!changed && !this.client.previewWatch) {
        continue;
      }
      const valueChanged = node.info.value !== value || node.info.rawHex !== rawHex;
      if (valueChanged) {
        node.prevValue = node.info.value;
        node.prevRawHex = node.info.rawHex;
        if (!error) {
          node.lastChangedAtMs = now;
          if (this.runState === "halted") {
            node.changedOnStop = true;
          }
        }
      }
      node.info.value = value;
      node.info.rawHex = rawHex;
      node.info.address = address;
      node.info.error = error;
      if (this.client.previewWatch) Object.assign(node.info, update);
      this.dirty.add(id);
    }
    if (this.dirty.size > 0) {
      if (!this.surfaces.hasVisibleSurface()) {
        this.dirty.clear();
        return;
      }
      if (!this.timer) {
        this.timer = setTimeout(() => this.flush(), UPDATE_COALESCE_MS);
      }
    }
  }

  private flush(): void {
    this.timer = undefined;
    if (this.dirty.size === 0) {
      return;
    }
    if (!this.surfaces.hasVisibleSurface()) {
      this.dirty.clear();
      return;
    }
    const now = Date.now();
    const updates: WatchValuePatch[] = [];
    for (const id of this.dirty) {
      const node = this.nodes.get(id);
      if (node) {
        updates.push(this.toValuePatch(node, now));
      }
    }
    this.dirty.clear();
    if (updates.length > 0) {
      this.surfaces.broadcastVisible({
        type: "patch",
        updates,
        runState: this.runState,
        connected: this.isTargetLive(),
      });
    }
  }

  setRunState(nextState: TargetRunState): void {
    const prev = this.runState;
    if (nextState !== prev) this.client.previewWatch?.invalidateReads();
    this.runState = nextState;
    if (nextState !== "halted") {
      this.locals.cancelPendingStopTimer();
    }
    if (nextState === "running" && prev !== "running") {
      for (const node of this.nodes.values()) {
        node.changedOnStop = false;
      }
      if (this.locals.onRunning()) {
        this.sendSnapshot();
      } else {
        this.surfaces.broadcastVisible({
          type: "state",
          runState: this.runState,
          connected: this.isTargetLive(),
          freshnessMs: freshnessMs(),
        });
      }
      return;
    }
    if (nextState === "disconnected") {
      this.client.previewWatch?.reset();
      for (const node of this.nodes.values())
        if (node.info.origin || node.info.tuning) {
          Object.assign(node.info, {
            address: null,
            value: "—",
            rawHex: null,
            origin: undefined,
            stale: true,
            tuning: undefined,
            confirmed: undefined,
            writable: false,
          });
        }
      if (this.timer) {
        clearTimeout(this.timer);
        this.timer = undefined;
      }
      this.dirty.clear();
      for (const node of this.nodes.values()) {
        node.lastChangedAtMs = null;
        node.changedOnStop = false;
      }
      this.watchpointsByAddr.clear();
      this.locals.clear();
      this.sendSnapshot();
      void this.refreshOfflineNodes(false);
      return;
    }
    this.surfaces.broadcastVisible({
      type: "state",
      runState: this.runState,
      connected: this.isTargetLive(),
      freshnessMs: freshnessMs(),
    });
  }

  async syncWatchpoints(): Promise<void> {
    await this.ops.syncWatchpoints();
  }

  async sync(): Promise<void> {
    await this.ops.sync();
  }

  async add(expr: string, reveal = false): Promise<WatchRowNode> {
    return this.ops.add(expr, reveal);
  }

  async modify(id: number, newExpr: string): Promise<void> {
    await this.ops.modify(id, newExpr);
  }

  async removeIds(ids: number[]): Promise<void> {
    await this.ops.removeIds(ids);
  }

  async expand(id: number): Promise<void> {
    await this.ops.expand(id);
  }

  async collapse(id: number): Promise<void> {
    await this.ops.collapse(id);
  }

  async setRate(ids: number[], rateHz: number): Promise<void> {
    await this.ops.setRate(ids, rateHz);
  }

  setFormat(id: number, format: WatchFormat): void {
    this.ops.setFormat(id, format);
  }

  reorder(newRootIds: number[]): void {
    this.ops.reorder(newRootIds);
  }

  async write(id: number, value: string): Promise<void> {
    await this.ops.write(id, value);
  }

  async configureColumnsPicker(): Promise<void> {
    const labels: Record<WatchColumnKey, string> = {
      type: "Type",
      address: "Address",
      rate: "Refresh Rate",
    };
    const items = ALL_OPTIONAL_COLUMNS.map((key) => ({
      label: labels[key],
      key,
      picked: this.visibleColumns.includes(key),
    }));
    const picked = await vscode.window.showQuickPick(items, {
      canPickMany: true,
      placeHolder: "Select optional Live Watch columns (Expression & Value are always shown)",
    });
    if (!picked) {
      return;
    }
    const next = ALL_OPTIONAL_COLUMNS.filter((key) => picked.some((item) => item.key === key));
    await this.updateVisibleColumns(next);
  }

  private async updateVisibleColumns(columns: WatchColumnKey[]): Promise<void> {
    this.visibleColumns = ALL_OPTIONAL_COLUMNS.filter((col) => columns.includes(col));
    this.saveState();
    this.surfaces.broadcast({
      type: "columns",
      columns: this.visibleColumns,
      widths: this.columnWidths,
    });
    await vscode.workspace
      .getConfiguration("haltd")
      .update("liveWatch.columns", this.visibleColumns, vscode.ConfigurationTarget.Workspace)
      .then(undefined, () => undefined);
  }

  async focusInputOrReveal(): Promise<void> {
    await this.surfaces.focusInputOrReveal();
  }

  async revealPanel(preserveFocus = false): Promise<void> {
    await this.surfaces.revealPanel(preserveFocus);
  }

  revealOnDebugStart(): void {
    this.surfaces.revealOnDebugStart();
  }

  async popOut(): Promise<void> {
    await this.surfaces.popOut();
  }

  async dockToPanel(): Promise<void> {
    await this.surfaces.dockToPanel();
  }

  resolveWebviewView(webviewView: vscode.WebviewView): void {
    this.surfaces.resolveWebviewView(webviewView);
  }

  private async handleMessage(msg: WebviewToHostMessage, sender: vscode.Webview): Promise<void> {
    try {
      switch (msg.type) {
        case "ready":
          this.sendSnapshot(sender);
          break;
        case "add":
          await this.add(msg.expr, false);
          break;
        case "modify":
          await this.modify(msg.id, msg.expr);
          break;
        case "remove":
          await this.removeIds(msg.ids);
          break;
        case "write":
          await this.write(msg.id, msg.value);
          break;
        case "expand":
          await this.expand(msg.id);
          break;
        case "collapse":
          await this.collapse(msg.id);
          break;
        case "setRate":
          await this.setRate(msg.ids, msg.rateHz);
          break;
        case "setFormat":
          this.setFormat(msg.id, msg.format);
          break;
        case "reorder":
          this.reorder(msg.rootIds);
          break;
        case "setColumns":
          await this.updateVisibleColumns(msg.columns.filter(isColumnKey));
          break;
        case "setColumnWidths":
          this.columnWidths = { ...DEFAULT_COLUMN_WIDTHS, ...msg.widths };
          this.saveState();
          this.surfaces.broadcastVisible(
            { type: "columnWidths", widths: this.columnWidths },
            sender,
          );
          break;
        case "complete": {
          const workspace = vscode.workspace.workspaceFolders?.[0]?.uri.fsPath;
          if (!this.client.connected) {
            const items: SymbolCompletionItem[] = this.offlineSymbols
              ? await this.offlineSymbols.list(msg.query, 40)
              : [];
            this.surfaces.sendTo(sender, { type: "completions", requestId: msg.requestId, items });
            return;
          }
          const reply = await this.client.call<{ items: SymbolCompletionItem[] }>(
            "symbols.complete",
            {
              query: msg.query,
              limit: 40,
              ...(workspace ? { workspace } : {}),
            },
          );
          this.surfaces.sendTo(sender, {
            type: "completions",
            requestId: msg.requestId,
            items: reply.items ?? [],
          });
          break;
        }
        case "pinLocal":
          await this.locals.pin(msg.id);
          break;
        case "addToTimeline":
          for (const expr of msg.exprs) {
            await this.actions.onAddToTimeline(expr);
          }
          break;
        case "viewMemory":
          await openMemoryView(msg.address, msg.name);
          break;
        case "toggleWatchpoint":
          await this.ops.toggleWatchpoint(msg.id, msg.access);
          break;
        case "copy":
          await vscode.env.clipboard.writeText(msg.text);
          break;
        case "popOut":
          await this.popOut();
          break;
        case "dockToPanel":
          await this.dockToPanel();
          break;
      }
    } catch (error) {
      const message = error instanceof Error ? error.message : String(error);
      this.surfaces.sendTo(sender, { type: "actionError", message });
    }
  }

  recordStackFrames(frames: unknown): void {
    this.locals.recordStackFrames(frames);
  }

  onTargetStopped(session?: vscode.DebugSession): void {
    this.client.previewWatch?.invalidateReads();
    this.locals.onTargetStopped(session);
  }

  async refreshLocals(
    session: vscode.DebugSession,
    stackItem?: vscode.DebugStackFrame | vscode.DebugThread,
  ): Promise<void> {
    await this.locals.refreshLocals(session, stackItem);
  }

  dispose(): void {
    this.locals.dispose();
    if (this.timer) {
      clearTimeout(this.timer);
      this.timer = undefined;
    }
    for (const d of this.disposables) {
      d.dispose();
    }
    this.surfaces.dispose();
  }
}
