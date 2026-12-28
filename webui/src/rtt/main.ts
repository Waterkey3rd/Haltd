import "../style.css";
import "../rtt.css";
import { Client } from "../client";
import { onLocaleChange, syncNavLinks, t, wireLangToggles } from "../i18n";
import { ThemeManager, type ThemePreference } from "../theme";
import { explainRttError, filterLogLines, type LevelFilter } from "./filters";
import { LineRing, type LogLine } from "./lineRing";
import { VirtualLogList } from "./virtualList";

const REFRESH_MS = 600;
const BINARY_DECODERS = new Set(["struct", "systemview", "lua"]);

interface ChannelInfo {
  index: number;
  name: string;
  direction: string;
  size: number;
  decoder: string;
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
window.addEventListener("message", (event) => {
  const msg = event.data as { type?: string; workspace?: string } | null;
  if (msg?.type === "haltd:set-workspace" && typeof msg.workspace === "string") {
    const url = new URL(window.location.href);
    url.searchParams.set("workspace", msg.workspace);
    window.history.replaceState(null, "", url.toString());
    syncNavLinks();
  }
});

const client = new Client();
const rings = new Map<number, LineRing>();
const subscribedChannels = new Set<number>();
let channelsCache: ChannelInfo[] = [];
let signalsCache: SignalInfo[] = [];
let selectedChannel: number | null = null;
let paused = false;
let showTimestamps = false;
let levelFilter: LevelFilter = "all";
let searchQuery = "";
let useRegex = false;
let currentVisible: LogLine[] = [];
let matchIdx = -1;
const sendHistory: string[] = [];
let sendHistPos = -1;
let exportReqId = 1;

const vlog = new VirtualLogList({
  viewport: byId("rtt-viewport"),
  onUserScrollChange: (pinned) => {
    if (!pinned && !paused) {
      setPaused(true);
    }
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

function activeChannelInfo(): ChannelInfo | undefined {
  return channelsCache.find((c) => c.direction === "up" && c.index === selectedChannel);
}

function isBinaryChannel(ch: ChannelInfo | undefined): boolean {
  return Boolean(ch && BINARY_DECODERS.has(ch.decoder.toLowerCase()));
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
  const chInfo = activeChannelInfo();
  const binary = isBinaryChannel(chInfo);
  byId("rtt-binary-notice").hidden = !binary;
  byId("rtt-viewport").hidden = binary;

  if (binary || selectedChannel === null) {
    currentVisible = [];
    byId("rtt-meta-count").textContent = "";
    return;
  }

  const ring = getOrCreateRing(selectedChannel);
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
  renderChannelList();
  syncView(true);
}

function ensureSubscribed(upChannels: ChannelInfo[]): void {
  for (const ch of upChannels) {
    if (isBinaryChannel(ch)) continue;
    getOrCreateRing(ch.index);
    if (!subscribedChannels.has(ch.index)) {
      subscribedChannels.add(ch.index);
      void client.call("rtt.subscribe", { ch: ch.index }).catch(() => {
        subscribedChannels.delete(ch.index);
      });
    }
  }
}

function renderChannelList(): void {
  const list = byId("rtt-channel-list");
  const up = channelsCache.filter((c) => c.direction === "up" && c.size > 0);
  list.replaceChildren();

  if (up.length === 0) {
    const empty = document.createElement("div");
    empty.className = "rtt-rail-empty";
    empty.textContent = t("rtt.noChannels");
    list.append(empty);
    return;
  }

  for (const ch of up) {
    const ring = rings.get(ch.index);
    const unread = ch.index === selectedChannel ? 0 : (ring?.unreadCount ?? 0);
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

    if (unread > 0) {
      const count = document.createElement("span");
      count.className = "rtt-ch-unread mono";
      count.textContent = unread > 999 ? "999+" : String(unread);
      top.append(count);
    }

    const sub = document.createElement("div");
    sub.className = "rtt-ch-sub mono";
    sub.textContent = `${ch.decoder}  ${ch.size} B`;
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
      if (client.channel === "preview") return setStatusBanner(t("tl.preview.rtt"), true);
      void (
        sig.seriesId === null
          ? client.call("timeline.add", { rttSignal: sig.name })
          : client.call("timeline.remove", { seriesId: sig.seriesId })
      ).then(refresh);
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

async function refresh(): Promise<void> {
  try {
    const [status, chReply, sigReply] = await Promise.all([
      client.call<RttState>("rtt.status"),
      client.call<{ channels: ChannelInfo[] }>("rtt.channels"),
      client.call<{ signals: SignalInfo[] }>("rtt.signals"),
    ]);
    const isErr = Boolean(status.error) || status.state === "stopped" || status.state === "idle";
    setStatusBanner(explainRttError(status.error, status.state), isErr);

    channelsCache = chReply.channels ?? [];
    signalsCache = sigReply.signals ?? [];

    const up = channelsCache.filter((c) => c.direction === "up" && c.size > 0);
    ensureSubscribed(up);
    if (selectedChannel === null && up.length > 0) {
      selectedChannel = up[0].index;
      syncView(true);
    } else if (selectedChannel !== null) {
      syncView(false);
    }
    renderChannelList();
    renderSignalsList();
  } catch {
    setStatusBanner(t("rtt.reconnecting"), true);
  }
}

function exportLogFile(): void {
  if (selectedChannel === null) return;
  const ring = getOrCreateRing(selectedChannel);
  const text = ring.exportPlainText(showTimestamps);
  const stamp = new Date().toISOString().replace(/[:.]/g, "-").slice(0, 19);
  const chName = (activeChannelInfo()?.name || `ch${selectedChannel}`).replace(
    /[^a-zA-Z0-9_-]/g,
    "_",
  );
  const filename = `rtt-${chName}-${stamp}.log`;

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

// Incoming RTT binary stream (keeps ALL subscribed channels cached in memory!)
client.onRtt = (channel, data) => {
  const ring = getOrCreateRing(channel);
  const isActive = channel === selectedChannel;
  ring.appendBytes(data, isActive);
  if (isActive) {
    syncView(false);
  } else {
    renderChannelList();
  }
};

client.onConnection = (connected) => {
  if (connected) {
    subscribedChannels.clear();
    for (const ring of rings.values()) {
      ring.markReconnectPending();
    }
    void refresh();
  } else {
    setStatusBanner(t("rtt.reconnecting"), true);
  }
};

// Toolbar controls
byId("rtt-pause").addEventListener("click", () => setPaused(!paused));
byId("rtt-clear").addEventListener("click", () => {
  if (selectedChannel === null) return;
  getOrCreateRing(selectedChannel).clear();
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

// Send bar with command history
const sendInput = byId<HTMLInputElement>("input");
sendInput.addEventListener("keydown", (e) => {
  if (e.key === "ArrowUp" && sendHistory.length > 0) {
    e.preventDefault();
    sendHistPos = sendHistPos < 0 ? sendHistory.length - 1 : Math.max(0, sendHistPos - 1);
    sendInput.value = sendHistory[sendHistPos] ?? "";
  } else if (e.key === "ArrowDown" && sendHistPos >= 0) {
    e.preventDefault();
    sendHistPos++;
    if (sendHistPos >= sendHistory.length) {
      sendHistPos = -1;
      sendInput.value = "";
    } else {
      sendInput.value = sendHistory[sendHistPos] ?? "";
    }
  }
});

byId<HTMLFormElement>("send").addEventListener("submit", async (event) => {
  event.preventDefault();
  if (client.channel === "preview") {
    setStatusBanner(t("tl.preview.rtt"), true);
    return;
  }
  const value = sendInput.value;
  if (value.trim()) {
    sendHistory.push(value);
    if (sendHistory.length > 50) sendHistory.shift();
  }
  sendHistPos = -1;
  await client
    .call("rtt.write", { ch: selectedChannel ?? 0, data: `${value}\n` })
    .catch((err) => setStatusBanner(err instanceof Error ? err.message : String(err), true));
  sendInput.value = "";
});

onLocaleChange(() => {
  renderChannelList();
  renderSignalsList();
  setPaused(paused);
  syncView(false);
});

setPaused(false);
client.connect();
setInterval(() => void refresh(), REFRESH_MS);
