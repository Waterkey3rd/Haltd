/**
 * Single unified daemon WebSocket transport for Live Watch.
 * Supports live streaming (`WatchClient`), offline ELF inspection (`symbols.inspect`),
 * workspace-scoped persistence, and Host Bridge hooks.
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

interface OfflineNode {
  name: string;
  expr: string;
  type: string;
  address: string | null;
  size: number | null;
  bitRange: string | null;
  scalarKind: WatchScalarKind | null;
  expandable: boolean;
  plottable: boolean;
  children: OfflineNode[];
}

interface SavedPrefs {
  columns: WatchColumnKey[];
  widths: ColumnWidths;
  formats: Record<string, WatchFormat>;
  watches: Array<{ expr: string; rateHz: number }>;
}

const prefsKey = (ws: string | null) => `haltd.watch.prefs.v2:${ws?.trim() || "default"}`;

function loadPrefs(ws: string | null): SavedPrefs {
  for (const key of [prefsKey(ws), "haltd.watch.prefs.v1"]) {
    try {
      const raw = localStorage.getItem(key);
      if (!raw) continue;
      const p = JSON.parse(raw) as Partial<SavedPrefs>;
      return {
        columns: Array.isArray(p.columns) ? p.columns : [...ALL_OPTIONAL_COLUMNS],
        widths: p.widths ? { ...DEFAULT_COLUMN_WIDTHS, ...p.widths } : { ...DEFAULT_COLUMN_WIDTHS },
        formats: p.formats && typeof p.formats === "object" ? p.formats : {},
        watches: Array.isArray(p.watches)
          ? p.watches.filter((w): w is { expr: string; rateHz: number } =>
              Boolean(w && typeof w.expr === "string" && w.expr.trim()),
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
  let needsResync = false;
  let resyncing = false;
  let nextOfflineId = -1;

  const savePrefs = () => {
    prefs.watches = rootIds
      .map((id) => nodes.get(id))
      .filter((n): n is WatchRowNode => Boolean(n))
      .map((n) => ({ expr: n.expr, rateHz: n.rateHz }));
    try {
      localStorage.setItem(prefsKey(workspace), JSON.stringify(prefs));
    } catch {
      // Ignore storage errors
    }
  };

  const makeRow = (info: WatchInfo, depth: number): WatchRowNode => ({
    ...info,
    key: info.expr,
    depth,
    expanded: false,
    format: prefs.formats[info.expr] ?? "default",
    prevValue: null,
    prevRawHex: null,
    lastChangedAtMs: null,
    elapsedMs: null,
    changedOnStop: false,
    watchpoint: null,
  });

  const makeOffline = (
    expr: string,
    rateHz: number,
    depth: number,
    parent: number | null,
    inspected?: OfflineNode | null,
    error: string | null = null,
  ): WatchRowNode =>
    makeRow(
      {
        id: nextOfflineId--,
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

  for (const s of prefs.watches) {
    const row = makeOffline(s.expr, s.rateHz, 0, null);
    nodes.set(row.id, row);
    rootIds.push(row.id);
  }

  const pushSnapshot = () => {
    const rows: WatchRowNode[] = [];
    visitWatchTree(rootIds, nodes, children, "visible", (n) => rows.push(n));
    emit({
      type: "snapshot",
      rows,
      columns: prefs.columns,
      widths: prefs.widths,
      freshnessMs: 2500,
      runState,
      connected,
    });
  };

  const markAllStale = (error?: string) => {
    needsResync = rootIds.length > 0;
    for (const row of nodes.values()) {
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
  };

  const inspectOffline = async (expr: string, depth = 1): Promise<OfflineNode | null> => {
    if (!client.isConnected) return null;
    try {
      const reply = await client.call<{ node?: OfflineNode }>("symbols.inspect", {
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
    if (connected || !client.isConnected || !rootIds.length) return;
    let changed = false;
    for (const id of [...rootIds]) {
      const row = nodes.get(id);
      if (!row || row.id > 0) continue;
      const hit = await inspectOffline(row.expr, 1);
      if (hit) {
        Object.assign(row, {
          name: hit.name,
          type: hit.type,
          address: hit.address,
          size: hit.size,
          bitRange: hit.bitRange,
          scalarKind: hit.scalarKind,
          expandable: hit.expandable,
          plottable: hit.plottable,
          error: null,
        });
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
    if (!saved.length) {
      needsResync = false;
      return;
    }
    resyncing = true;
    const cur = watch;
    try {
      cur.reset();
      const nextNodes = new Map<number, WatchRowNode>();
      const nextRoots: number[] = [];
      for (const item of saved) {
        if (watch !== cur || !connected) return;
        try {
          const info = await cur.dispatch<WatchInfo>("watch.add", item);
          nextNodes.set(info.id, makeRow(info, 0));
          nextRoots.push(info.id);
        } catch (err) {
          const row = makeOffline(
            item.expr,
            item.rateHz,
            0,
            null,
            null,
            err instanceof Error ? err.message : String(err),
          );
          nextNodes.set(row.id, row);
          nextRoots.push(row.id);
        }
      }
      if (watch !== cur || !connected) return;
      nodes.clear();
      children.clear();
      for (const [id, r] of nextNodes) nodes.set(id, r);
      rootIds = nextRoots;
      needsResync = false;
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
      const prev = connected;
      connected = Boolean(st.connected);
      runState = !connected ? "disconnected" : st.halted ? "halted" : "running";
      if (!watch) return;
      const initial = new URLSearchParams(location.search).get("expr");
      if (initial && !nodes.size) await handle({ type: "add", expr: initial });
      if (!connected) {
        if (prev) {
          watch.reset();
          markAllStale();
        }
        await refreshOfflineRoots();
      } else if (needsResync || (!prev && rootIds.length > 0)) {
        await resyncLive();
        return;
      }
      pushSnapshot();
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
      if (row.value !== v.value || row.rawHex !== v.rawHex) {
        row.prevValue = row.value;
        row.prevRawHex = row.rawHex;
        row.lastChangedAtMs = now;
      }
      Object.assign(row, v);
      updates.push({
        ...v,
        prevValue: row.prevValue,
        prevRawHex: row.prevRawHex,
        lastChangedAtMs: row.lastChangedAtMs,
        elapsedMs: row.lastChangedAtMs !== null ? 0 : null,
        changedOnStop: false,
      });
    }
    if (updates.length) emit({ type: "patch", updates, runState, connected });
  };

  const handleConnection = (ok: boolean) => {
    if (ok) {
      watch ??= new WatchClient(client, onWatchValues, `web-${crypto.randomUUID()}`, isVisible);
      if (rootIds.length) needsResync = true;
      void syncStatus();
    } else {
      watch?.reset();
      watch = undefined;
      markAllStale();
      connected = false;
      runState = "disconnected";
      pushSnapshot();
      emit({ type: "state", runState, connected, freshnessMs: 2500 });
    }
  };

  const addExpression = async (expr: string, reveal = false) => {
    const clean = expr.trim();
    if (!clean) return;
    const existing = rootIds.find((id) => nodes.get(id)?.expr === clean);
    if (existing !== undefined) {
      if (reveal) emit({ type: "revealRow", id: existing });
      return;
    }
    const row =
      connected && watch
        ? makeRow(await watchCall<WatchInfo>("watch.add", { expr: clean, rateHz: 10 }), 0)
        : makeOffline(clean, 10, 0, null, await inspectOffline(clean, 1));
    nodes.set(row.id, row);
    if (!rootIds.includes(row.id)) rootIds.push(row.id);
    savePrefs();
    pushSnapshot();
    if (reveal) emit({ type: "revealRow", id: row.id });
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
          forgetDescendants(msg.id, children, (c) => nodes.delete(c));
          const old = nodes.get(msg.id);
          const row =
            connected && watch
              ? makeRow(
                  msg.id <= 0
                    ? await watchCall<WatchInfo>("watch.add", {
                        expr: msg.expr,
                        rateHz: old?.rateHz ?? 10,
                      })
                    : await watchCall<WatchInfo>("watch.modify", { id: msg.id, expr: msg.expr }),
                  0,
                )
              : makeOffline(
                  msg.expr,
                  old?.rateHz ?? 10,
                  0,
                  null,
                  await inspectOffline(msg.expr, 1),
                );
          if (row.id !== msg.id) nodes.delete(msg.id);
          nodes.set(row.id, row);
          rootIds = rootIds.map((r) => (r === msg.id ? row.id : r));
          savePrefs();
          pushSnapshot();
          break;
        }
        case "remove":
          for (const id of msg.ids) {
            if (id > 0 && connected && watch) await watchCall("watch.remove", { id });
            forgetDescendants(id, children, (c) => nodes.delete(c));
            nodes.delete(id);
            rootIds = rootIds.filter((r) => r !== id);
          }
          savePrefs();
          pushSnapshot();
          break;
        case "write":
          await watchCall("watch.write", { id: msg.id, value: msg.value });
          break;
        case "expand": {
          const parent = nodes.get(msg.id);
          if (!parent) return;
          parent.expanded = true;
          const kidRows =
            connected && watch && msg.id > 0
              ? (await watchCall<WatchInfo[]>("watch.expand", { id: msg.id })).map((k) =>
                  makeRow(k, parent.depth + 1),
                )
              : ((await inspectOffline(parent.expr, 2))?.children ?? []).map((c) =>
                  makeOffline(c.expr, parent.rateHz, parent.depth + 1, parent.id, c),
                );
          for (const kr of kidRows) nodes.set(kr.id, kr);
          children.set(
            msg.id,
            kidRows.map((k) => k.id),
          );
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
        case "setRate":
          for (const id of msg.ids) {
            if (id > 0 && connected && watch)
              await watchCall("watch.setRate", { id, rateHz: msg.rateHz });
            visitWatchTree([id], nodes, children, "all", (r) => {
              r.rateHz = msg.rateHz;
            });
          }
          savePrefs();
          pushSnapshot();
          break;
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
          const res = connected
            ? await client.call<{ items: SymbolCompletionItem[] }>("symbols.complete", {
                query: msg.query,
                limit: 25,
                ...(workspace ? { workspace } : {}),
              })
            : await client.call<{ items?: SymbolCompletionItem[] }>("symbols.list", {
                ...(workspace ? { workspace } : {}),
                ...(msg.query.trim() ? { filter: msg.query.trim() } : {}),
                limit: 25,
              });
          emit({ type: "completions", requestId: msg.requestId, items: res.items ?? [] });
          break;
        }
        case "addToTimeline":
          if (embedded) runHostAction("addToTimeline", { exprs: msg.exprs });
          else {
            const exprs = connected ? (await appendSignals(client, msg.exprs)).exprs : msg.exprs;
            await client.call("timeline.presets.appendSignals", {
              ...(workspace ? { workspace } : {}),
              exprs,
            });
            options?.onPlotAdded?.();
          }
          break;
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
    connected = false;
    runState = "disconnected";
    markAllStale(note.reason);
    pushSnapshot();
  });
  const offHost = subscribeHostCommands((msg) => {
    if (msg.type === "haltd:watch-add") void addExpression(msg.expr, Boolean(msg.reveal));
    else if (msg.type === "haltd:watch-focus") emit({ type: "focusAddInput" });
    else if (msg.type === "haltd:watch-columns") {
      prefs.columns = msg.columns.filter((c): c is WatchColumnKey =>
        (ALL_OPTIONAL_COLUMNS as readonly string[]).includes(c),
      );
      savePrefs();
      emit({ type: "columns", columns: prefs.columns, widths: prefs.widths });
    } else if (msg.type === "haltd:refresh") void syncStatus();
    else if (msg.type === "haltd:set-workspace" && msg.workspace) {
      workspace = msg.workspace;
      void syncStatus();
    }
  });

  if (ownedClient) client.connect();
  else if (client.isConnected) handleConnection(true);
  const statusTimer = window.setInterval(() => {
    if (watch && isVisible()) void syncStatus();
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
