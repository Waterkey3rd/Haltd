import { Client } from "../../client";
import { appendPreviewSignals } from "../../previewCapture";
import { PreviewWatch } from "../../previewWatch";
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
  type WatchValuePatch,
  type WebviewToHostMessage,
} from "../../shared/liveWatchProtocol";

export interface WatchTransport {
  readonly isStandalone: boolean;
  send(msg: WebviewToHostMessage): void;
  onMessage(listener: (msg: HostToWebviewMessage) => void): () => void;
}

declare function acquireVsCodeApi(): {
  postMessage(message: WebviewToHostMessage): void;
};

export function createWatchTransport(): WatchTransport {
  if (typeof acquireVsCodeApi === "function") {
    const api = acquireVsCodeApi();
    return {
      isStandalone: false,
      send: (msg) => api.postMessage(msg),
      onMessage: (listener) => {
        const handler = (event: MessageEvent<HostToWebviewMessage>) => {
          if (event.data && typeof event.data === "object") {
            listener(event.data);
          }
        };
        window.addEventListener("message", handler);
        return () => window.removeEventListener("message", handler);
      },
    };
  }
  return createWsWatchTransport();
}

const PREFS_KEY = "haltd.watch.prefs.v1";

function loadStandalonePrefs(): {
  columns: WatchColumnKey[];
  widths: ColumnWidths;
  formats: Record<string, WatchFormat>;
} {
  try {
    const raw = localStorage.getItem(PREFS_KEY);
    if (raw) {
      const parsed = JSON.parse(raw);
      return {
        columns: Array.isArray(parsed.columns) ? parsed.columns : [...ALL_OPTIONAL_COLUMNS],
        widths: parsed.widths
          ? { ...DEFAULT_COLUMN_WIDTHS, ...parsed.widths }
          : { ...DEFAULT_COLUMN_WIDTHS },
        formats: parsed.formats && typeof parsed.formats === "object" ? parsed.formats : {},
      };
    }
  } catch {
    // Ignore storage errors
  }
  return { columns: [...ALL_OPTIONAL_COLUMNS], widths: { ...DEFAULT_COLUMN_WIDTHS }, formats: {} };
}

function createWsWatchTransport(): WatchTransport {
  const client = new Client();
  const listeners = new Set<(msg: HostToWebviewMessage) => void>();
  const emit = (msg: HostToWebviewMessage) => {
    for (const l of listeners) l(msg);
  };

  const prefs = loadStandalonePrefs();
  const savePrefs = () => {
    try {
      localStorage.setItem(PREFS_KEY, JSON.stringify(prefs));
    } catch {
      // Ignore storage errors
    }
  };

  let watch: PreviewWatch | undefined;
  function watchCall<T>(method: string, params: object = {}): Promise<T> {
    return watch ? watch.dispatch<T>(method, params) : client.call<T>(method, params);
  }
  const nodes = new Map<number, WatchRowNode>();
  const children = new Map<number, number[]>();
  let rootIds: number[] = [];
  let connected = false;
  let runState: TargetRunState = "disconnected";
  let previewNeedsResync = false;
  let resyncing = false;
  let nextOfflineId = -1;

  const makeRow = (info: WatchInfo, depth: number, expanded = false): WatchRowNode => {
    const key = info.expr;
    return {
      ...info,
      key,
      depth,
      expanded,
      format: prefs.formats[key] ?? "default",
      prevValue: null,
      prevRawHex: null,
      lastChangedAtMs: null,
      elapsedMs: null,
      changedOnStop: false,
      watchpoint: null,
    };
  };

  const orderedRows = (): WatchRowNode[] => {
    const out: WatchRowNode[] = [];
    const visit = (id: number) => {
      const node = nodes.get(id);
      if (!node) return;
      out.push(node);
      if (node.expanded) {
        for (const cid of children.get(id) ?? []) visit(cid);
      }
    };
    for (const rid of rootIds) visit(rid);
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

  const resyncPreview = async () => {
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
          const id = nextOfflineId--;
          nextNodes.set(
            id,
            makeRow(
              {
                id,
                parent: null,
                name: item.expr,
                expr: item.expr,
                type: "",
                expandable: false,
                writable: false,
                rateHz: item.rateHz,
                value: "—",
                error: err instanceof Error ? err.message : String(err),
                plottable: false,
                address: null,
                bitRange: null,
                size: null,
                rawHex: null,
                scalarKind: null,
              },
              0,
            ),
          );
          nextRootIds.push(id);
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
    try {
      const st = await client.call<{ connected?: boolean; halted?: boolean }>("session.status");
      const prevConnected = connected;
      connected = Boolean(st.connected);
      runState = !connected ? "disconnected" : st.halted ? "halted" : "running";
      if (watch) {
        const initial = new URLSearchParams(location.search).get("expr");
        if (initial && !nodes.size && connected) await handle({ type: "add", expr: initial });
        if (!connected) {
          if (prevConnected) {
            watch.reset();
            previewNeedsResync = nodes.size > 0;
            for (const row of nodes.values()) {
              Object.assign(row, {
                value: "—",
                address: null,
                rawHex: null,
                origin: undefined,
                tuning: undefined,
                stale: true,
                writable: false,
              });
            }
          }
        } else if (previewNeedsResync || (!prevConnected && rootIds.length > 0)) {
          await resyncPreview();
          return;
        }
        pushSnapshot();
        return;
      }
      const list = await client
        .call<{ watches?: WatchInfo[] }>("watch.list")
        .catch(() => ({ watches: [] }));
      if (Array.isArray(list.watches) && nodes.size === 0) {
        for (const w of list.watches) {
          if (w.parent === null) {
            nodes.set(w.id, makeRow(w, 0));
            if (!rootIds.includes(w.id)) rootIds.push(w.id);
          }
        }
      }
      pushSnapshot();
    } catch {
      connected = false;
      runState = "disconnected";
      pushSnapshot();
    }
  };

  client.onIdentityError = (message) => {
    connected = false;
    runState = "disconnected";
    emit({ type: "actionError", message });
    pushSnapshot();
  };

  client.onConnection = (ok) => {
    if (ok) {
      if (client.channel === "preview") {
        if (!watch) {
          watch = new PreviewWatch(
            client,
            (values) => client.onWatchUpdate?.(values),
            "web-" + crypto.randomUUID(),
            () => !document.hidden,
          );
        }
        if (rootIds.length > 0) {
          previewNeedsResync = true;
        }
      }
      void syncStatus();
    } else {
      if (watch) {
        watch.reset();
        watch = undefined;
        previewNeedsResync = rootIds.length > 0;
        for (const row of nodes.values()) {
          Object.assign(row, {
            value: "—",
            address: null,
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

  client.onDisconnected = (note) => {
    if (!watch) return;
    watch.reset();
    previewNeedsResync = nodes.size > 0;
    connected = false;
    runState = "disconnected";
    for (const row of nodes.values()) {
      Object.assign(row, {
        value: "—",
        address: null,
        rawHex: null,
        origin: undefined,
        tuning: undefined,
        stale: true,
        writable: false,
        error: note.reason,
      });
    }
    pushSnapshot();
  };
  client.onWatchUpdate = (values: WatchValue[]) => {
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

  const handle = async (msg: WebviewToHostMessage) => {
    try {
      switch (msg.type) {
        case "ready":
          pushSnapshot();
          break;
        case "add": {
          const info = await watchCall<WatchInfo>("watch.add", { expr: msg.expr, rateHz: 10 });
          nodes.set(info.id, makeRow(info, 0));
          if (!rootIds.includes(info.id)) rootIds.push(info.id);
          pushSnapshot();
          break;
        }
        case "modify": {
          const forgetDescendants = (id: number) => {
            for (const cid of children.get(id) ?? []) {
              forgetDescendants(cid);
              nodes.delete(cid);
            }
            children.delete(id);
          };
          forgetDescendants(msg.id);
          if (msg.id <= 0 && watch && connected) {
            const old = nodes.get(msg.id);
            const info = await watchCall<WatchInfo>("watch.add", {
              expr: msg.expr,
              rateHz: old?.rateHz ?? 10,
            });
            nodes.delete(msg.id);
            nodes.set(info.id, makeRow(info, 0));
            rootIds = rootIds.map((r) => (r === msg.id ? info.id : r));
            pushSnapshot();
            break;
          }
          const info = await watchCall<WatchInfo>("watch.modify", { id: msg.id, expr: msg.expr });
          nodes.set(info.id, makeRow(info, 0));
          pushSnapshot();
          break;
        }
        case "remove": {
          const forgetDescendants = (id: number) => {
            for (const cid of children.get(id) ?? []) {
              forgetDescendants(cid);
              nodes.delete(cid);
            }
            children.delete(id);
          };
          for (const id of msg.ids) {
            if (id > 0) {
              await watchCall("watch.remove", { id });
            }
            forgetDescendants(id);
            nodes.delete(id);
            rootIds = rootIds.filter((r) => r !== id);
          }
          pushSnapshot();
          break;
        }
        case "write":
          await watchCall("watch.write", { id: msg.id, value: msg.value });
          break;
        case "expand": {
          const parent = nodes.get(msg.id);
          if (!parent) return;
          const kids = await watchCall<WatchInfo[]>("watch.expand", { id: msg.id });
          parent.expanded = true;
          const kidIds: number[] = [];
          for (const k of kids) {
            nodes.set(k.id, makeRow(k, parent.depth + 1));
            kidIds.push(k.id);
          }
          children.set(msg.id, kidIds);
          pushSnapshot();
          break;
        }
        case "collapse": {
          const parent = nodes.get(msg.id);
          if (!parent) return;
          await watchCall("watch.collapse", { id: msg.id });
          parent.expanded = false;
          pushSnapshot();
          break;
        }
        case "setRate": {
          for (const id of msg.ids) {
            if (id > 0) {
              await watchCall("watch.setRate", { id, rateHz: msg.rateHz });
            }
            const applyLocal = (rowId: number) => {
              const row = nodes.get(rowId);
              if (!row) return;
              row.rateHz = msg.rateHz;
              for (const cid of children.get(rowId) ?? []) applyLocal(cid);
            };
            applyLocal(id);
          }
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
          rootIds = msg.rootIds.filter((id) => nodes.has(id));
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
          const res = await client.call<{ items: SymbolCompletionItem[] }>("symbols.complete", {
            query: msg.query,
            limit: 25,
          });
          emit({ type: "completions", requestId: msg.requestId, items: res.items ?? [] });
          break;
        }
        case "addToTimeline":
          if (client.channel === "preview") {
            const exprs = connected
              ? (await appendPreviewSignals(client, msg.exprs)).exprs
              : msg.exprs;
            await client.call("timeline.presets.appendSignals", { exprs });
            break;
          }
          for (const expr of msg.exprs) {
            await client.call("timeline.add", { expr, mode: "auto" });
          }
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

  client.connect();
  setInterval(() => {
    if (watch && !document.hidden) {
      void syncStatus();
    }
  }, 1000);

  return {
    isStandalone: true,
    send: (msg) => void handle(msg),
    onMessage: (listener) => {
      listeners.add(listener);
      return () => listeners.delete(listener);
    },
  };
}
