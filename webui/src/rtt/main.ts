import "../style.css";
import "../rtt.css";
import { Client } from "../client";
import { getLocale, onLocaleChange, syncNavLinks, t, wireLangToggles } from "../i18n";
import { isActiveRttUpChannel, type RttChannelInfo } from "../protocol";
import { ThemeManager, type ThemePreference } from "../theme";
import { explainRttError, filterLogLines, type LevelFilter } from "./filters";
import { LineRing, type LogLine } from "./lineRing";
import {
  applyChannelParserSelection,
  openPluginsManagerModal,
  syncParserSelector,
} from "./pluginControls";
import {
  type ExternalByteChannelInfo,
  findLiveOperatorForChannel,
  formatDerivedRowAsLogLine,
  formatHexPreview,
  type LiveOperatorSummary,
  type LiveOverlayIncremental,
  type PluginSummaryInfo,
} from "./streamParsers";
import { VirtualLogList } from "./virtualList";

const REFRESH_MS = 600;
const OVERLAY_POLL_MS = 160;
const BINARY_DECODERS = new Set(["struct", "systemview", "raw", "auto-struct"]);

interface ChannelInfo extends RttChannelInfo {
  bytes: number;
  frames: number;
  lost: number;
  resyncs: number;
}

interface SignalInfo {
  name: string;
  value: number | null;
  seriesId: number | null;
}

interface RttState {
  state: string;
  error: string | null;
}

const byId = <T extends HTMLElement>(id: string) => document.getElementById(id) as T;
const loc = (en: string, zh: string) => (getLocale() === "zh-CN" ? zh : en);

const themeManager = new ThemeManager();
wireLangToggles();

const themeSelect = byId<HTMLSelectElement>("theme-select");
if (themeSelect) {
  themeSelect.value = themeManager.getPreference();
  themeSelect.addEventListener("change", () => {
    themeManager.setPreference(themeSelect.value as ThemePreference);
  });
}
themeManager.onChange(() => syncNavLinks());

let workspace: string | null =
  new URLSearchParams(window.location.search).get("workspace")?.trim() || null;
window.addEventListener("message", (event) => {
  const msg = event.data as { type?: string; workspace?: string } | null;
  if (msg?.type === "haltd:set-workspace" && typeof msg.workspace === "string") {
    workspace = msg.workspace;
    const url = new URL(window.location.href);
    url.searchParams.set("workspace", msg.workspace);
    window.history.replaceState(null, "", url.toString());
    syncNavLinks();
  }
});

const client = new Client();
const rings = new Map<number, LineRing>();
const parserRings = new Map<string, LineRing>();
const parserCursors = new Map<string, number>();
const subscribedRtt = new Set<number>();
const subscribedBytes = new Set<number>();

let channelsCache: ChannelInfo[] = [];
let availableUp: ChannelInfo[] = [];
let externalChannels: ExternalByteChannelInfo[] = [];
let signalsCache: SignalInfo[] = [];
let pluginsCache: PluginSummaryInfo[] = [];
let liveOperatorsCache: LiveOperatorSummary[] = [];

let selectedChannel: number | null = null;
let paused = false;
let showTimestamps = false;
let levelFilter: LevelFilter = "all";
let searchQuery = "";
let useRegex = false;
let currentVisible: LogLine[] = [];
let matchIdx = -1;
let exportReqId = 1;

const vlog = new VirtualLogList({
  viewport: byId("rtt-viewport"),
  onUserScrollChange: (pinned) => {
    if (!pinned && !paused) setPaused(true);
  },
});

function getOrCreateRing(ch: number): LineRing {
  let ring = rings.get(ch);
  if (!ring) {
    ring = new LineRing();
    rings.set(ch, ring);
  }
  return ring;
}

function getOrCreateParserRing(operatorId: string): LineRing {
  let ring = parserRings.get(operatorId);
  if (!ring) {
    ring = new LineRing();
    parserRings.set(operatorId, ring);
  }
  return ring;
}

function activeRttInfo(): ChannelInfo | undefined {
  return channelsCache.find((c) => c.direction === "up" && c.index === selectedChannel);
}

function isBinaryRttChannel(ch: ChannelInfo | undefined): boolean {
  return Boolean(ch && BINARY_DECODERS.has(ch.decoder.toLowerCase()));
}

function activeChannelOperator(): LiveOperatorSummary | null {
  if (selectedChannel === null) return null;
  return findLiveOperatorForChannel(liveOperatorsCache, selectedChannel);
}

function activeRing(): LineRing | null {
  if (selectedChannel === null) return null;
  const op = activeChannelOperator();
  if (op) return getOrCreateParserRing(op.operatorId);
  return getOrCreateRing(selectedChannel);
}

function setPaused(next: boolean): void {
  paused = next;
  vlog.setPaused(paused);
  const btn = byId<HTMLButtonElement>("rtt-pause");
  btn.setAttribute("aria-pressed", String(paused));
  btn.title = t(paused ? "rtt.resume" : "rtt.pause");
  btn.setAttribute("aria-label", btn.title);
  byId("rtt-pause-icon").hidden = paused;
  byId("rtt-resume-icon").hidden = !paused;
}

function syncView(forceScrollBottom = false): void {
  byId("rtt-binary-notice").hidden = true;
  byId("rtt-viewport").hidden = false;

  const ring = activeRing();
  if (!ring || selectedChannel === null) {
    currentVisible = [];
    vlog.setItems([], true);
    byId("rtt-meta-count").textContent = "";
    return;
  }

  ring.markRead();
  const all = ring.snapshot();
  const filtered = filterLogLines(all, {
    level: levelFilter,
    query: searchQuery,
    regex: useRegex,
  });

  const searchInput = byId<HTMLInputElement>("rtt-search");
  searchInput.classList.toggle("is-invalid", Boolean(filtered.regexError));
  searchInput.title = filtered.regexError ?? "";

  currentVisible = filtered.visible;
  if (matchIdx >= currentVisible.length) {
    matchIdx = currentVisible.length - 1;
  }
  vlog.setItems(currentVisible, forceScrollBottom);
  byId("rtt-meta-count").textContent = t("rtt.linesCount", {
    shown: currentVisible.length,
    total: all.length,
  });
}

function selectChannel(ch: number): void {
  if (selectedChannel === ch) return;
  selectedChannel = ch;
  matchIdx = -1;
  getOrCreateRing(ch).markRead();
  syncParserBar();
  renderChannelList();
  renderExternalStreamsList();
  syncView(true);
}

function ensureSubscribed(upChannels: ChannelInfo[], extChannels: ExternalByteChannelInfo[]): void {
  for (const ch of upChannels) {
    getOrCreateRing(ch.index);
    if (isBinaryRttChannel(ch)) {
      if (!subscribedBytes.has(ch.index)) {
        subscribedBytes.add(ch.index);
        void client
          .call("source.subscribeBytes", { channels: [ch.index], fromStart: true })
          .catch(() => {
            subscribedBytes.delete(ch.index);
          });
      }
    } else if (!subscribedRtt.has(ch.index)) {
      subscribedRtt.add(ch.index);
      void client.call("rtt.subscribe", { ch: ch.index }).catch(() => {
        subscribedRtt.delete(ch.index);
      });
    }
  }
  const newExt: number[] = [];
  for (const ext of extChannels) {
    getOrCreateRing(ext.channel);
    if (!subscribedBytes.has(ext.channel)) {
      subscribedBytes.add(ext.channel);
      newExt.push(ext.channel);
    }
  }
  if (newExt.length > 0) {
    void client.call("source.subscribeBytes", { channels: newExt, fromStart: true }).catch(() => {
      for (const c of newExt) subscribedBytes.delete(c);
    });
  }
}

function syncParserBar(): void {
  syncParserSelector(
    byId<HTMLSelectElement>("rtt-parser-select"),
    byId("rtt-parser-status"),
    byId<HTMLButtonElement>("rtt-parser-apply"),
    {
      selectedChannel,
      plugins: pluginsCache,
      liveOperators: liveOperatorsCache,
      workspace,
    },
  );
}

function renderChannelList(): void {
  const list = byId("rtt-channel-list");
  list.replaceChildren();
  if (availableUp.length === 0) {
    const empty = document.createElement("div");
    empty.className = "rtt-rail-empty";
    empty.textContent = t("rtt.noChannels");
    list.append(empty);
    return;
  }
  for (const ch of availableUp) {
    const ring = rings.get(ch.index);
    const unread = ch.index === selectedChannel ? 0 : (ring?.unreadCount ?? 0);
    const op = findLiveOperatorForChannel(liveOperatorsCache, ch.index);
    const btn = document.createElement("button");
    btn.type = "button";
    btn.className = `rtt-ch-item${ch.index === selectedChannel ? " is-active" : ""}`;
    btn.onclick = () => selectChannel(ch.index);

    const top = document.createElement("div");
    top.className = "rtt-ch-top";
    const nameEl = document.createElement("span");
    nameEl.className = "rtt-ch-name mono";
    nameEl.textContent = `#${ch.index} ${ch.name || `ch${ch.index}`}`;
    top.append(nameEl);
    if (op) {
      const badge = document.createElement("span");
      badge.className = "rtt-ch-badge mono";
      badge.textContent = "plugin";
      top.append(badge);
    } else if (unread > 0) {
      const count = document.createElement("span");
      count.className = "rtt-ch-unread mono";
      count.textContent = unread > 999 ? "999+" : String(unread);
      top.append(count);
    }

    const sub = document.createElement("div");
    sub.className = "rtt-ch-sub mono";
    sub.textContent = `${op ? op.pluginId : ch.decoder}  ${ch.size} B`;
    if (ch.lost > 0) {
      const lost = document.createElement("span");
      lost.className = "rtt-ch-lost";
      lost.textContent = t("rtt.lostBytes", { lost: ch.lost });
      sub.append("  ", lost);
    }
    btn.append(top, sub);
    list.append(btn);
  }
}

function renderExternalStreamsList(): void {
  const heading = byId("ext-streams-heading");
  heading.textContent = loc("External Streams (UART / CAN)", "外部字节流 (UART / CAN)");
  const list = byId("ext-stream-list");
  list.replaceChildren();
  if (externalChannels.length === 0) {
    const empty = document.createElement("div");
    empty.className = "rtt-rail-empty";
    empty.textContent = loc(
      "No external streams. Enable a source plugin (e.g. uart-serial).",
      "无外部字节流。可在 Plugins 启用串口/CAN 源插件。",
    );
    list.append(empty);
    return;
  }
  for (const ch of externalChannels) {
    const ring = rings.get(ch.channel);
    const unread = ch.channel === selectedChannel ? 0 : (ring?.unreadCount ?? 0);
    const op = findLiveOperatorForChannel(liveOperatorsCache, ch.channel);
    const btn = document.createElement("button");
    btn.type = "button";
    btn.className = `rtt-ch-item${ch.channel === selectedChannel ? " is-active" : ""}`;
    btn.onclick = () => selectChannel(ch.channel);

    const top = document.createElement("div");
    top.className = "rtt-ch-top";
    const nameEl = document.createElement("span");
    nameEl.className = "rtt-ch-name mono";
    nameEl.textContent = `#${ch.channel} ${ch.name}`;
    top.append(nameEl);
    if (op) {
      const badge = document.createElement("span");
      badge.className = "rtt-ch-badge mono";
      badge.textContent = "plugin";
      top.append(badge);
    } else if (unread > 0) {
      const count = document.createElement("span");
      count.className = "rtt-ch-unread mono";
      count.textContent = unread > 999 ? "999+" : String(unread);
      top.append(count);
    }

    const sub = document.createElement("div");
    sub.className = "rtt-ch-sub mono";
    sub.textContent = `${op ? op.pluginId : ch.role}  ${ch.totalBytes} B`;
    btn.append(top, sub);
    list.append(btn);
  }
}

function renderSignalsList(): void {
  const list = byId("rtt-signal-list");
  list.replaceChildren();
  if (signalsCache.length === 0) {
    const empty = document.createElement("div");
    empty.className = "rtt-rail-empty";
    empty.textContent = t("rtt.noSignals");
    list.append(empty);
    return;
  }
  for (const sig of signalsCache) {
    const row = document.createElement("div");
    row.className = "rtt-sig-row";
    const name = document.createElement("span");
    name.className = "rtt-sig-name mono";
    name.textContent = sig.name;
    name.title = sig.name;
    const val = document.createElement("span");
    val.className = "rtt-sig-val mono";
    val.textContent = sig.value === null ? "—" : sig.value.toPrecision(5);
    const btn = document.createElement("button");
    btn.type = "button";
    btn.className = "mini-btn";
    btn.textContent = t(sig.seriesId === null ? "rtt.addTimeline" : "rtt.removeTimeline");
    btn.onclick = () => {
      void (
        sig.seriesId === null
          ? client.call("rtt.plot", { rttSignal: sig.name })
          : client.call("rtt.unplot", { seriesId: sig.seriesId })
      )
        .then(refresh)
        .catch((err) => setStatusBanner(String(err), true));
    };
    row.append(name, val, btn);
    list.append(row);
  }
}

function setStatusBanner(text: string, isError: boolean): void {
  const stateEl = byId("state");
  stateEl.textContent = text;
  stateEl.classList.toggle("is-error", isError);
  const dot = byId("rtt-conn-dot");
  dot.className = `status-dot ${isError ? "disconnected" : "connected"}`;
}

async function pollActiveParserOverlay(): Promise<void> {
  const op = activeChannelOperator();
  if (!op) return;
  const sinceSeq = parserCursors.get(op.operatorId) ?? 0;
  try {
    const res = await client.call<{
      revision: number;
      overlays: LiveOverlayIncremental[];
    }>("source.derivedOverlays", { operatorId: op.operatorId, sinceSeq });
    const ov = res.overlays?.[0];
    if (!ov || ov.nextSeq <= sinceSeq) return;
    parserCursors.set(op.operatorId, ov.nextSeq);
    const ring = getOrCreateParserRing(op.operatorId);
    let appended = 0;
    for (const tbl of ov.tables ?? []) {
      for (const row of tbl.rows ?? []) {
        const line = formatDerivedRowAsLogLine(row, tbl.columns ?? []);
        const tsMs = row.tNs > 1e12 ? Math.round(row.tNs / 1e6) : Date.now();
        appended += ring.appendText(`${line}\n`, true, tsMs);
      }
    }
    if (appended > 0) {
      syncView(false);
    }
  } catch {
    // Overlay poll optional
  }
}

async function refresh(): Promise<void> {
  try {
    const [status, sessionStatus, chReply, sigReply, srcReply, plugReply] = await Promise.all([
      client.call<RttState>("rtt.status"),
      client.call<{ connected?: boolean }>("session.status").catch(() => ({ connected: false })),
      client.call<{ channels: ChannelInfo[] }>("rtt.channels"),
      client.call<{ signals: SignalInfo[] }>("rtt.signals"),
      client.call<{ byteChannels: ExternalByteChannelInfo[] }>("source.list").catch(() => ({
        byteChannels: [],
      })),
      client
        .call<{ plugins: PluginSummaryInfo[]; liveOperators: LiveOperatorSummary[] }>(
          "plugin.list",
          workspace ? { workspace } : {},
        )
        .catch(() => ({ plugins: [], liveOperators: [] })),
    ]);

    channelsCache = chReply.channels ?? [];
    availableUp = channelsCache.filter(isActiveRttUpChannel);
    externalChannels = srcReply.byteChannels ?? [];
    signalsCache = sigReply.signals ?? [];
    pluginsCache = plugReply.plugins ?? [];
    liveOperatorsCache = plugReply.liveOperators ?? [];

    const hasExternal = externalChannels.length > 0;
    const isErr =
      !hasExternal &&
      (Boolean(status.error) || status.state === "stopped" || status.state === "idle");
    const statusText =
      hasExternal && (status.state === "idle" || status.state === "stopped")
        ? loc(
            `External streams active (${externalChannels.length})`,
            `外部字节流运行中 (${externalChannels.length})`,
          )
        : explainRttError(status.error, status.state, Boolean(sessionStatus.connected));
    setStatusBanner(statusText, isErr);

    ensureSubscribed(availableUp, externalChannels);
    if (selectedChannel === null) {
      if (availableUp.length > 0) {
        selectedChannel = availableUp[0].index;
        syncView(true);
      } else if (externalChannels.length > 0) {
        selectedChannel = externalChannels[0].channel;
        syncView(true);
      }
    } else {
      syncView(false);
    }
    syncParserBar();
    renderChannelList();
    renderExternalStreamsList();
    renderSignalsList();
  } catch {
    setStatusBanner(t("rtt.reconnecting"), true);
  }
}

function exportLogFile(): void {
  const ring = activeRing();
  if (!ring || selectedChannel === null) return;
  const text = ring.exportPlainText(showTimestamps);
  const stamp = new Date().toISOString().replace(/[:.]/g, "-").slice(0, 19);
  const extInfo = externalChannels.find((c) => c.channel === selectedChannel);
  const chName = (activeRttInfo()?.name || extInfo?.name || `ch${selectedChannel}`).replace(
    /[^a-zA-Z0-9_-]/g,
    "_",
  );
  const filename = `stream-${chName}-${stamp}.log`;

  if (window.parent && window.parent !== window) {
    window.parent.postMessage(
      {
        type: "haltd:save-export",
        requestId: exportReqId++,
        kind: "log",
        defaultFilename: filename,
        textContent: text,
      },
      "*",
    );
    return;
  }

  const blob = new Blob([text], { type: "text/plain;charset=utf-8" });
  const url = URL.createObjectURL(blob);
  const a = document.createElement("a");
  a.href = url;
  a.download = filename;
  a.click();
  setTimeout(() => URL.revokeObjectURL(url), 1000);
}

client.onRtt = (channel, data) => {
  const ring = getOrCreateRing(channel);
  const isActive = channel === selectedChannel && !activeChannelOperator();
  ring.appendBytes(data, isActive);
  if (isActive) {
    syncView(false);
  } else {
    renderChannelList();
  }
};

client.onBytes = (frame) => {
  const ring = getOrCreateRing(frame.channel);
  const isActive = frame.channel === selectedChannel && !activeChannelOperator();
  const isBinaryRtt =
    frame.channel < 16 &&
    isBinaryRttChannel(
      channelsCache.find((c) => c.direction === "up" && c.index === frame.channel),
    );
  if (isBinaryRtt) {
    ring.appendText(formatHexPreview(frame.data, frame.byteOffset), isActive);
  } else {
    ring.appendBytes(frame.data, isActive);
  }
  if (isActive) {
    syncView(false);
  } else if (frame.channel < 16) {
    renderChannelList();
  } else {
    renderExternalStreamsList();
  }
};

client.onConnection = (connected) => {
  if (connected) {
    subscribedRtt.clear();
    subscribedBytes.clear();
    for (const ring of rings.values()) ring.markReconnectPending();
    void refresh();
  } else {
    setStatusBanner(t("rtt.reconnecting"), true);
  }
};

// Parser plugin switcher & Plugins Manager
byId("rtt-parser-apply").addEventListener("click", () => {
  if (selectedChannel === null) return;
  const ch = selectedChannel;
  const chosen = byId<HTMLSelectElement>("rtt-parser-select").value;
  void applyChannelParserSelection(client, ch, chosen, pluginsCache, liveOperatorsCache, workspace)
    .then((opId) => {
      if (opId) {
        parserRings.delete(opId);
        parserCursors.set(opId, 0);
      }
      return refresh();
    })
    .then(() => {
      syncView(true);
      void pollActiveParserOverlay();
    })
    .catch((err) => setStatusBanner(String(err), true));
});

byId("rtt-plugins-btn").addEventListener("click", () => {
  openPluginsManagerModal(client, workspace, refresh);
});

// Toolbar controls
byId("rtt-pause").addEventListener("click", () => setPaused(!paused));
byId("rtt-clear").addEventListener("click", () => {
  const ring = activeRing();
  if (!ring) return;
  ring.clear();
  matchIdx = -1;
  syncView(true);
});
byId("rtt-ts").addEventListener("click", () => {
  showTimestamps = !showTimestamps;
  byId("rtt-ts").setAttribute("aria-pressed", String(showTimestamps));
  vlog.setShowTimestamps(showTimestamps);
});
byId("rtt-regex").addEventListener("click", () => {
  useRegex = !useRegex;
  byId("rtt-regex").setAttribute("aria-pressed", String(useRegex));
  matchIdx = -1;
  syncView(false);
});
byId<HTMLInputElement>("rtt-search").addEventListener("input", (e) => {
  searchQuery = (e.target as HTMLInputElement).value;
  matchIdx = -1;
  syncView(false);
});
byId("rtt-prev").addEventListener("click", () => {
  if (currentVisible.length === 0) return;
  matchIdx = matchIdx <= 0 ? currentVisible.length - 1 : matchIdx - 1;
  setPaused(true);
  vlog.setHighlightIndex(matchIdx);
});
byId("rtt-next").addEventListener("click", () => {
  if (currentVisible.length === 0) return;
  matchIdx = matchIdx < 0 || matchIdx >= currentVisible.length - 1 ? 0 : matchIdx + 1;
  setPaused(true);
  vlog.setHighlightIndex(matchIdx);
});
byId("rtt-copy").addEventListener("click", () => {
  const text = currentVisible.map((l) => l.plain).join("\n");
  void navigator.clipboard.writeText(text).then(() => {
    const meta = byId("rtt-meta-count");
    const prev = meta.textContent;
    meta.textContent = t("rtt.copied", { count: currentVisible.length });
    setTimeout(() => {
      if (meta.textContent === t("rtt.copied", { count: currentVisible.length })) {
        meta.textContent = prev;
      }
    }, 1800);
  });
});
byId("rtt-export").addEventListener("click", () => exportLogFile());

for (const btn of document.querySelectorAll<HTMLButtonElement>("[data-rtt-level]")) {
  btn.addEventListener("click", () => {
    levelFilter = (btn.dataset.rttLevel as LevelFilter) || "all";
    for (const other of document.querySelectorAll<HTMLButtonElement>("[data-rtt-level]")) {
      other.setAttribute("aria-pressed", String(other === btn));
    }
    matchIdx = -1;
    syncView(false);
  });
}

onLocaleChange(() => {
  syncParserBar();
  renderChannelList();
  renderExternalStreamsList();
  renderSignalsList();
  setPaused(paused);
  syncView(false);
});

setPaused(false);
client.connect();
setInterval(() => void refresh(), REFRESH_MS);
setInterval(() => void pollActiveParserOverlay(), OVERLAY_POLL_MS);
