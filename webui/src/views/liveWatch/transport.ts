/**
 * Single unified daemon WebSocket transport for Live Watch.
 *
 * Replaces the legacy dual `acquireVsCodeApi()` + 2,400-line `vscode-ext/src/liveWatch/*`
 * controller stack. Supports both live streaming (`WatchClient`), offline static ELF
 * inspection/expansion (`symbols.inspect` / `symbols.list`), workspace-scoped persistence,
 * and cross-IDE Host Bridge hooks (`viewMemory`, `toggleWatchpoint`, `popOut`, `addToTimeline`).
 */

import { appendSignals } from "../../captureClient";
import { Client } from "../../client";
import { isEmbeddedInIdeHost, runHostAction, subscribeHostCommands } from "../../core/hostBridge";
import type { WatchInfo, WatchValue } from "../../protocol";
import {
  ALL_OPTIONAL_COLUMNS,
  type ColumnWidths,
  DEFAULT_COLUMN_WIDTHS,
  type HostToWebviewMessage,
  type SymbolCompletionItem,
  type TargetRunState,
  type WatchColumnKey,
  type WatchFormat,
  type WatchRowNode,
  type WatchScalarKind,
  type WatchValuePatch,
  type WebviewToHostMessage,
} from "../../shared/liveWatchProtocol";
import { forgetDescendants, reorderWatchRoots, visitWatchTree } from "../../shared/watchTree";
import { WatchClient } from "../../watchClient";

export interface WatchTransport {
  readonly isStandalone: boolean;
  readonly hideNav?: boolean;
  send(msg: WebviewToHostMessage): void;
  onMessage(listener: (msg: HostToWebviewMessage) => void): () => void;
  dispose?(): void;
}

export interface WsWatchTransportOptions {
  client?: Client;
  getWorkspace?: () => string | null;
  isActive?: () => boolean;
  onPlotAdded?: () => void;
  hideNav?: boolean;
}

interface OfflineInspectNode {
  name: string;
  expr: string;
  type: string;
  address: string | null;
  size: number | null;
  bitRange: string | null;
  scalarKind: WatchScalarKind | null;
  expandable: boolean;
  plottable: boolean;
  children: OfflineInspectNode[];
}

interface SavedWatchPrefs {
  columns: WatchColumnKey[];
  widths: ColumnWidths;
  formats: Record<string, WatchFormat>;
  watches: Array<{ expr: string; rateHz: number }>;
}

const PREFS_PREFIX = "haltd.watch.prefs.v2:";

function prefsKeyFor(workspace: string | null): string {
  return `${PREFS_PREFIX}${workspace?.trim() || "default"}`;
}

function loadPrefs(workspace: string | null): SavedWatchPrefs {
  const keys = [prefsKeyFor(workspace), "haltd.watch.prefs.v1"];
  for (const key of keys) {
    try {
      const raw = localStorage.getItem(key);
      if (!raw) continue;
      const parsed = JSON.parse(raw) as Partial<SavedWatchPrefs>;
      return {
        columns: Array.isArray(parsed.columns) ? parsed.columns : [...ALL_OPTIONAL_COLUMNS],
        widths: parsed.widths
          ? { ...DEFAULT_COLUMN_WIDTHS, ...parsed.widths }
          : { ...DEFAULT_COLUMN_WIDTHS },
        formats: parsed.formats && typeof parsed.formats === "object" ? parsed.formats : {},
        watches: Array.isArray(parsed.watches)
          ? parsed.watches.filter((w): w is { expr: string; rateHz: number } =>
              Boolean(w && typeof w.expr === "string" && w.expr.trim().length > 0),
            )
          : [],
      };
    } catch {
      // Ignore storage errors
    }
  }
  return {
    columns: [...ALL_OPTIONAL_COLUMNS],
    widths: { ...DEFAULT_COLUMN_WIDTHS },
    formats: {},
    watches: [],
  };
}

export function createWatchTransport(options?: WsWatchTransportOptions): WatchTransport {
  const ownedClient = !options?.client;
  const client = options?.client ?? new Client();
  const embedded = isEmbeddedInIdeHost();
  const isVisible = () => !document.hidden && (options?.isActive ? options.isActive() : true);
  const listeners = new Set<(msg: HostToWebviewMessage) => void>();
  const emit = (msg: HostToWebviewMessage) => {
    for (const l of listeners) l(msg);
  };

  let workspace =
    options?.getWorkspace?.()?.trim() ||
    new URLSearchParams(window.location.search).get("workspace")?.trim() ||
    null;

  const prefs = loadPrefs(workspace);
  let watch: WatchClient | undefined;
  const watchCall = <T>(method: string, params: object = {}): Promise<T> =>
    watch ? watch.dispatch<T>(method, params) : Promise.reject(new Error("Not connected"));

  const nodes = new Map<number, WatchRowNode>();
  const children = new Map<number, number[]>();
  let rootIds: number[] = [];
  let connected = false;
  let runState: TargetRunState = "disconnected";
  let previewNeedsResync = false;
  let resyncing = false;
  let nextOfflineId = -1;

  const savePrefs = () => {
    prefs.watches = rootIds
      .map((id) => nodes.get(id))
      .filter((n): n is WatchRowNode => Boolean(n))
      .map((n) => ({ expr: n.expr, rateHz: n.rateHz }));
    try {
      localStorage.setItem(prefsKeyFor(workspace), JSON.stringify(prefs));
    } catch {
      // Ignore storage errors
    }
  };

  const makeRow = (info: WatchInfo, depth: number, expanded = false): WatchRowNode => ({
    ...info,
    key: info.expr,
    depth,
    expanded,
    format: prefs.formats[info.expr] ?? "default",
    prevValue: null,
    prevRawHex: null,
    lastChangedAtMs: null,
    elapsedMs: null,
    changedOnStop: false,
    watchpoint: null,
  });

  const makeOfflineNode = (
    expr: string,
    rateHz: number,
    depth: number,
    parent: number | null,
    inspected?: OfflineInspectNode | null,
    error: string | null = null,
  ): WatchRowNode => {
    const id = nextOfflineId--;
    return makeRow(
      {
        id,
        parent,
        name: inspected?.name || expr,
        expr: inspected?.expr || expr,
        type: inspected?.type || "",
        expandable: Boolean(inspected?.expandable),
        writable: false,
        rateHz,
        value: "—",
        error,
        plottable: Boolean(inspected?.plottable),
        address: inspected?.address ?? null,
        bitRange: inspected?.bitRange ?? null,
        size: inspected?.size ?? null,
        rawHex: null,
        scalarKind: inspected?.scalarKind ?? null,
      },
      depth,
    );
  };

  // Seed persisted watches immediately as offline placeholders.
  for (const saved of prefs.watches) {
    const row = makeOfflineNode(saved.expr, saved.rateHz, 0, null);
    nodes.set(row.id, row);
    rootIds.push(row.id);
  }

  const orderedRows = (): WatchRowNode[] => {
    const out: WatchRowNode[] = [];
    visitWatchTree(rootIds, nodes, children, "visible", (node) => out.push(node));
    return out;
  };

  const pushSnapshot = () =>
    emit({
      type: "snapshot",
      rows: orderedRows(),
      columns: prefs.columns,
      widths: prefs.widths,
      freshnessMs: 2500,
      runState,
      connected,
    });

  const inspectOffline = async (expr: string, depth = 1): Promise<OfflineInspectNode | null> => {
    if (!client.isConnected) return null;
    try {
      const reply = await client.call<{ node?: OfflineInspectNode }>("symbols.inspect", {
        ...(workspace ? { workspace } : {}),
        expr,
        depth,
      });
      return reply.node ?? null;
    } catch {
      return null;
    }
  };

  const refreshOfflineRoots = async () => {
    if (connected || !client.isConnected || rootIds.length === 0) return;
    let changed = false;
    for (const id of [...rootIds]) {
      const row = nodes.get(id);
      if (!row || row.id > 0) continue;
      const inspected = await inspectOffline(row.expr, 1);
      if (inspected) {
        row.name = inspected.name;
        row.type = inspected.type;
        row.address = inspected.address;
        row.size = inspected.size;
        row.bitRange = inspected.bitRange;
        row.scalarKind = inspected.scalarKind;
        row.expandable = inspected.expandable;
        row.plottable = inspected.plottable;
        row.error = null;
        changed = true;
      }
    }
    if (changed) pushSnapshot();
  };

  const resyncLive = async () => {
    if (!watch || !connected || resyncing) return;
    const saved = rootIds
      .map((id) => nodes.get(id))
      .filter((n): n is WatchRowNode => Boolean(n))
      .map((n) => ({ expr: n.expr, rateHz: n.rateHz }));
    if (saved.length === 0) {
      previewNeedsResync = false;
      return;
    }
    resyncing = true;
    const currentWatch = watch;
    try {
      currentWatch.reset();
      const nextNodes = new Map<number, WatchRowNode>();
      const nextRootIds: number[] = [];
      for (const item of saved) {
        if (watch !== currentWatch || !connected) return;
        try {
          const info = await currentWatch.dispatch<WatchInfo>("watch.add", item);
          nextNodes.set(info.id, makeRow(info, 0));
          nextRootIds.push(info.id);
        } catch (err) {
          const row = makeOfflineNode(
            item.expr,
            item.rateHz,
            0,
            null,
            null,
            err instanceof Error ? err.message : String(err),
          );
          nextNodes.set(row.id, row);
          nextRootIds.push(row.id);
        }
      }
      if (watch !== currentWatch || !connected) return;
      nodes.clear();
      children.clear();
      for (const [id, row] of nextNodes) nodes.set(id, row);
      rootIds = nextRootIds;
      previewNeedsResync = false;
      pushSnapshot();
    } finally {
      resyncing = false;
    }
  };

  const syncStatus = async () => {
    if (!client.isConnected) return;
    try {
      const st = await client.call<{ connected?: boolean; halted?: boolean; workspace?: string }>(
        "session.status",
      );
      if (!workspace && st.workspace) workspace = st.workspace;
      const prevConnected = connected;
      connected = Boolean(st.connected);
      runState = !connected ? "disconnected" : st.halted ? "halted" : "running";
      if (watch) {
        const initial = new URLSearchParams(location.search).get("expr");
        if (initial && !nodes.size) await handle({ type: "add", expr: initial });
        if (!connected) {
          if (prevConnected) {
            watch.reset();
            previewNeedsResync = nodes.size > 0;
            for (const row of nodes.values()) {
              Object.assign(row, {
                value: "—",
                rawHex: null,
                origin: undefined,
                tuning: undefined,
                stale: true,
                writable: false,
              });
            }
          }
          await refreshOfflineRoots();
        } else if (previewNeedsResync || (!prevConnected && rootIds.length > 0)) {
          await resyncLive();
          return;
        }
        pushSnapshot();
      }
    } catch {
      connected = false;
      runState = "disconnected";
      pushSnapshot();
    }
  };

  const onWatchValues = (values: WatchValue[]) => {
    const now = Date.now();
    const updates: WatchValuePatch[] = [];
    for (const v of values) {
      const row = nodes.get(v.id);
      if (!row) continue;
      const changed = row.value !== v.value || row.rawHex !== v.rawHex;
      if (changed) {
        row.prevValue = row.value;
        row.prevRawHex = row.rawHex;
        row.lastChangedAtMs = now;
      }
      row.value = v.value;
      row.rawHex = v.rawHex;
      row.address = v.address;
      row.error = v.error;
      if (watch) Object.assign(row, v);
      updates.push({
        ...(watch
          ? {
              origin: v.origin,
              stale: v.stale,
              ageNs: v.ageNs,
              capturedAtNs: v.capturedAtNs,
              tuning: v.tuning,
              confirmed: v.confirmed,
              writable: v.writable,
            }
          : {}),
        id: row.id,
        value: row.value,
        rawHex: row.rawHex,
        address: row.address,
        error: row.error,
        prevValue: row.prevValue,
        prevRawHex: row.prevRawHex,
        lastChangedAtMs: row.lastChangedAtMs,
        elapsedMs: row.lastChangedAtMs !== null ? 0 : null,
        changedOnStop: false,
      });
    }
    if (updates.length > 0) {
      emit({ type: "patch", updates, runState, connected });
    }
  };

  const handleConnection = (ok: boolean) => {
    if (ok) {
      if (!watch) {
        watch = new WatchClient(client, onWatchValues, `web-${crypto.randomUUID()}`, isVisible);
      }
      if (rootIds.length > 0) previewNeedsResync = true;
      void syncStatus();
    } else {
      if (watch) {
        watch.reset();
        watch = undefined;
        previewNeedsResync = rootIds.length > 0;
        for (const row of nodes.values()) {
          Object.assign(row, {
            value: "—",
            rawHex: null,
            origin: undefined,
            tuning: undefined,
            stale: true,
            writable: false,
          });
        }
      }
      connected = false;
      runState = "disconnected";
      pushSnapshot();
      emit({ type: "state", runState, connected, freshnessMs: 2500 });
    }
  };

  const addExpression = async (expr: string, reveal = false) => {
    const clean = expr.trim();
    if (!clean) return;
    const existingId = rootIds.find((id) => nodes.get(id)?.expr === clean);
    if (existingId !== undefined) {
      if (reveal) emit({ type: "revealRow", id: existingId });
      return;
    }
    let addedId: number;
    if (connected && watch) {
      const info = await watchCall<WatchInfo>("watch.add", { expr: clean, rateHz: 10 });
      nodes.set(info.id, makeRow(info, 0));
      if (!rootIds.includes(info.id)) rootIds.push(info.id);
      addedId = info.id;
    } else {
      const inspected = await inspectOffline(clean, 1);
      const row = makeOfflineNode(clean, 10, 0, null, inspected);
      nodes.set(row.id, row);
      rootIds.push(row.id);
      addedId = row.id;
    }
    savePrefs();
    pushSnapshot();
    if (reveal) emit({ type: "revealRow", id: addedId });
  };

  const handle = async (msg: WebviewToHostMessage) => {
    try {
      switch (msg.type) {
        case "ready":
          pushSnapshot();
          if (client.isConnected) void syncStatus();
          break;
        case "add":
          await addExpression(msg.expr, false);
          break;
        case "modify": {
          forgetDescendants(msg.id, children, (child) => nodes.delete(child));
          if (connected && watch) {
            if (msg.id <= 0) {
              const old = nodes.get(msg.id);
              const info = await watchCall<WatchInfo>("watch.add", {
                expr: msg.expr,
                rateHz: old?.rateHz ?? 10,
              });
              nodes.delete(msg.id);
              nodes.set(info.id, makeRow(info, 0));
              rootIds = rootIds.map((r) => (r === msg.id ? info.id : r));
            } else {
              const info = await watchCall<WatchInfo>("watch.modify", {
                id: msg.id,
                expr: msg.expr,
              });
              nodes.set(info.id, makeRow(info, 0));
            }
          } else {
            const old = nodes.get(msg.id);
            const inspected = await inspectOffline(msg.expr, 1);
            const row = makeOfflineNode(msg.expr, old?.rateHz ?? 10, 0, null, inspected);
            nodes.delete(msg.id);
            nodes.set(row.id, row);
            rootIds = rootIds.map((r) => (r === msg.id ? row.id : r));
          }
          savePrefs();
          pushSnapshot();
          break;
        }
        case "remove": {
          for (const id of msg.ids) {
            if (id > 0 && connected && watch) await watchCall("watch.remove", { id });
            forgetDescendants(id, children, (child) => nodes.delete(child));
            nodes.delete(id);
            rootIds = rootIds.filter((r) => r !== id);
          }
          savePrefs();
          pushSnapshot();
          break;
        }
        case "write":
          await watchCall("watch.write", { id: msg.id, value: msg.value });
          break;
        case "expand": {
          const parent = nodes.get(msg.id);
          if (!parent) return;
          if (connected && watch && msg.id > 0) {
            const kids = await watchCall<WatchInfo[]>("watch.expand", { id: msg.id });
            parent.expanded = true;
            const kidIds: number[] = [];
            for (const k of kids) {
              nodes.set(k.id, makeRow(k, parent.depth + 1));
              kidIds.push(k.id);
            }
            children.set(msg.id, kidIds);
          } else {
            const inspected = await inspectOffline(parent.expr, 2);
            parent.expanded = true;
            const kidIds: number[] = [];
            for (const child of inspected?.children ?? []) {
              const row = makeOfflineNode(
                child.expr,
                parent.rateHz,
                parent.depth + 1,
                parent.id,
                child,
              );
              nodes.set(row.id, row);
              kidIds.push(row.id);
            }
            children.set(msg.id, kidIds);
          }
          pushSnapshot();
          break;
        }
        case "collapse": {
          const parent = nodes.get(msg.id);
          if (!parent) return;
          if (connected && watch && msg.id > 0) await watchCall("watch.collapse", { id: msg.id });
          parent.expanded = false;
          pushSnapshot();
          break;
        }
        case "setRate": {
          for (const id of msg.ids) {
            if (id > 0 && connected && watch) {
              await watchCall("watch.setRate", { id, rateHz: msg.rateHz });
            }
            visitWatchTree([id], nodes, children, "all", (row) => {
              row.rateHz = msg.rateHz;
            });
          }
          savePrefs();
          pushSnapshot();
          break;
        }
        case "setFormat": {
          const row = nodes.get(msg.id);
          if (row) {
            row.format = msg.format;
            prefs.formats[row.key] = msg.format;
            savePrefs();
            emit({ type: "metaPatch", rows: [row], runState, connected });
          }
          break;
        }
        case "reorder":
          rootIds = reorderWatchRoots(rootIds, msg.rootIds);
          savePrefs();
          pushSnapshot();
          break;
        case "setColumns":
          prefs.columns = msg.columns;
          savePrefs();
          emit({ type: "columns", columns: prefs.columns, widths: prefs.widths });
          break;
        case "setColumnWidths":
          prefs.widths = msg.widths;
          savePrefs();
          emit({ type: "columnWidths", widths: prefs.widths });
          break;
        case "complete": {
          if (connected) {
            const res = await client.call<{ items: SymbolCompletionItem[] }>("symbols.complete", {
              query: msg.query,
              limit: 25,
              ...(workspace ? { workspace } : {}),
            });
            emit({ type: "completions", requestId: msg.requestId, items: res.items ?? [] });
          } else {
            const res = await client.call<{ items?: SymbolCompletionItem[] }>("symbols.list", {
              ...(workspace ? { workspace } : {}),
              ...(msg.query.trim() ? { filter: msg.query.trim() } : {}),
              limit: 25,
            });
            emit({ type: "completions", requestId: msg.requestId, items: res.items ?? [] });
          }
          break;
        }
        case "addToTimeline": {
          if (embedded) {
            runHostAction("addToTimeline", { exprs: msg.exprs });
            break;
          }
          const exprs = connected ? (await appendSignals(client, msg.exprs)).exprs : msg.exprs;
          await client.call("timeline.presets.appendSignals", {
            ...(workspace ? { workspace } : {}),
            exprs,
          });
          options?.onPlotAdded?.();
          break;
        }
        case "viewMemory":
          runHostAction("viewMemory", { address: msg.address, name: msg.name });
          break;
        case "toggleWatchpoint": {
          const row = nodes.get(msg.id);
          runHostAction("toggleWatchpoint", {
            id: msg.id,
            access: msg.access,
            address: row?.address ?? null,
            size: row?.size ?? 4,
            expr: row?.expr ?? "",
          });
          break;
        }
        case "popOut":
          runHostAction("popOutLiveWatch");
          break;
        case "dockToPanel":
          runHostAction("dockLiveWatch");
          break;
        case "copy":
          void navigator.clipboard?.writeText(msg.text);
          break;
        default:
          break;
      }
    } catch (err) {
      emit({ type: "actionError", message: err instanceof Error ? err.message : String(err) });
    }
  };

  const offIdErr = client.subscribeIdentityError((message) => {
    connected = false;
    runState = "disconnected";
    emit({ type: "actionError", message });
    pushSnapshot();
  });
  const offConn = client.subscribeConnection(handleConnection);
  const offDisc = client.subscribeDisconnected((note) => {
    if (!watch) return;
    watch.reset();
    previewNeedsResync = nodes.size > 0;
    connected = false;
    runState = "disconnected";
    for (const row of nodes.values()) {
      Object.assign(row, {
        value: "—",
        rawHex: null,
        origin: undefined,
        tuning: undefined,
        stale: true,
        writable: false,
        error: note.reason,
      });
    }
    pushSnapshot();
  });
  const offHost = subscribeHostCommands((msg) => {
    if (msg.type === "haltd:watch-add") {
      void addExpression(msg.expr, Boolean(msg.reveal));
    } else if (msg.type === "haltd:watch-focus") {
      emit({ type: "focusAddInput" });
    } else if (msg.type === "haltd:watch-columns") {
      const valid = msg.columns.filter((c): c is WatchColumnKey =>
        (ALL_OPTIONAL_COLUMNS as readonly string[]).includes(c),
      );
      prefs.columns = valid;
      savePrefs();
      emit({ type: "columns", columns: prefs.columns, widths: prefs.widths });
    } else if (msg.type === "haltd:refresh") {
      void syncStatus();
    } else if (msg.type === "haltd:set-workspace" && msg.workspace) {
      workspace = msg.workspace;
      void syncStatus();
    }
  });

  if (ownedClient) {
    client.connect();
  } else if (client.isConnected) {
    handleConnection(true);
  }
  const statusTimer = window.setInterval(() => {
    if (watch && isVisible()) {
      void syncStatus();
    }
  }, 1000);

  return {
    isStandalone: !embedded,
    hideNav: options?.hideNav,
    dispose: () => {
      window.clearInterval(statusTimer);
      offIdErr();
      offConn();
      offDisc();
      offHost();
      watch?.reset();
      listeners.clear();
    },
    send: (msg) => void handle(msg),
    onMessage: (listener) => {
      listeners.add(listener);
      return () => listeners.delete(listener);
    },
  };
}
