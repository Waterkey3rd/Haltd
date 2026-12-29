/**
 * Declarative Preact Console Surface (SEGGER RTT + External Byte Streams UART/CAN).
 *
 * Replaces legacy imperative `rtt/main.ts` + `rtt.html` + `rtt/pluginControls.ts`
 * while reusing canonical `filters.ts`, `lineRing.ts`, `streamParsers.ts`, and
 * `VirtualLogList` over the shared SPA `Client` WebSocket (0 extra connections).
 */

import { useCallback, useEffect, useRef, useState } from "preact/hooks";
import type { Client } from "../client";
import { t } from "../i18n";
import { KitIcon } from "../kit/ui";
import { isActiveRttUpChannel, type RttChannelInfo } from "../protocol";
import { explainRttError, filterLogLines, type LevelFilter } from "../rtt/filters";
import { LineRing, type LogLine } from "../rtt/lineRing";
import {
  type ExternalByteChannelInfo,
  findLiveOperatorForChannel,
  formatDerivedRowAsLogLine,
  formatHexPreview,
  isByteStreamOperator,
  type LiveOperatorSummary,
  type LiveOverlayIncremental,
  type PluginSummaryInfo,
} from "../rtt/streamParsers";
import { VirtualLogList } from "../rtt/virtualList";

const REFRESH_MS = 650;
const OVERLAY_POLL_MS = 180;
const BINARY_DECODERS = new Set(["struct", "systemview", "raw", "auto-struct"]);
const CONSOLE_ICONS = {
  play: "M4.5 3.2 12.5 8l-8 4.8V3.2Z",
  pause: "M5.5 3.5v9M10.5 3.5v9",
  search: "M7 2.5a4.5 4.5 0 1 0 0 9 4.5 4.5 0 0 0 0-9zM10.5 10.5L13.5 13.5",
  up: "M4.5 9.5 8 6l3.5 3.5",
  down: "M4.5 6.5 8 10l3.5-3.5",
};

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

export interface ConsoleSurfaceProps {
  client: Client;
  active: boolean;
  workspace: string | null;
  localeTick: number;
  compact?: boolean;
  onOpenPlugins: () => void;
  onPlotChanged?: () => void;
}

export function ConsoleSurface(props: ConsoleSurfaceProps) {
  const { client, active, workspace, localeTick, compact, onOpenPlugins, onPlotChanged } = props;
  void localeTick;

  const [statusText, setStatusText] = useState(() => t("rtt.connecting"));
  const [statusIsError, setStatusIsError] = useState(false);
  const [availableUp, setAvailableUp] = useState<ChannelInfo[]>([]);
  const [externalChannels, setExternalChannels] = useState<ExternalByteChannelInfo[]>([]);
  const [signals, setSignals] = useState<SignalInfo[]>([]);
  const [plugins, setPlugins] = useState<PluginSummaryInfo[]>([]);
  const [liveOperators, setLiveOperators] = useState<LiveOperatorSummary[]>([]);

  const [selectedChannel, setSelectedChannel] = useState<number | null>(null);
  const [parserDraft, setParserDraft] = useState<string>("");
  const [paused, setPaused] = useState(false);
  const [showTimestamps, setShowTimestamps] = useState(false);
  const [levelFilter, setLevelFilter] = useState<LevelFilter>("all");
  const [searchQuery, setSearchQuery] = useState("");
  const [useRegex, setUseRegex] = useState(false);
  const [regexError, setRegexError] = useState<string | null>(null);
  const [metaText, setMetaText] = useState("");
  const [unreadTick, setUnreadTick] = useState(0);

  const viewportRef = useRef<HTMLDivElement>(null);
  const vlogRef = useRef<VirtualLogList | null>(null);
  const ringsRef = useRef(new Map<number, LineRing>());
  const parserRingsRef = useRef(new Map<string, LineRing>());
  const parserCursorsRef = useRef(new Map<string, number>());
  const subRttRef = useRef(new Set<number>());
  const subBytesRef = useRef(new Set<number>());
  const visibleLinesRef = useRef<LogLine[]>([]);
  const matchIdxRef = useRef(-1);
  const exportReqIdRef = useRef(1);

  const channelsRef = useRef<ChannelInfo[]>([]);
  const liveOpsRef = useRef<LiveOperatorSummary[]>([]);
  const selectedRef = useRef<number | null>(null);
  const filterRef = useRef({ level: levelFilter, query: searchQuery, regex: useRegex });
  selectedRef.current = selectedChannel;
  liveOpsRef.current = liveOperators;
  filterRef.current = { level: levelFilter, query: searchQuery, regex: useRegex };

  const getOrCreateRing = useCallback((ch: number): LineRing => {
    let ring = ringsRef.current.get(ch);
    if (!ring) {
      ring = new LineRing();
      ringsRef.current.set(ch, ring);
    }
    return ring;
  }, []);

  const getOrCreateParserRing = useCallback((opId: string): LineRing => {
    let ring = parserRingsRef.current.get(opId);
    if (!ring) {
      ring = new LineRing();
      parserRingsRef.current.set(opId, ring);
    }
    return ring;
  }, []);

  const activeOperator = useCallback((): LiveOperatorSummary | null => {
    const ch = selectedRef.current;
    return ch === null ? null : findLiveOperatorForChannel(liveOpsRef.current, ch);
  }, []);

  const activeRing = useCallback((): LineRing | null => {
    const ch = selectedRef.current;
    if (ch === null) return null;
    const op = activeOperator();
    return op ? getOrCreateParserRing(op.operatorId) : getOrCreateRing(ch);
  }, [activeOperator, getOrCreateParserRing, getOrCreateRing]);

  const syncView = useCallback(
    (forceScrollBottom = false) => {
      const vlog = vlogRef.current;
      const ring = activeRing();
      if (!vlog || !ring || selectedRef.current === null) {
        visibleLinesRef.current = [];
        vlog?.setItems([], true);
        setMetaText("");
        setRegexError(null);
        return;
      }
      ring.markRead();
      const all = ring.snapshot();
      const filtered = filterLogLines(all, filterRef.current);
      setRegexError(filtered.regexError ?? null);
      visibleLinesRef.current = filtered.visible;
      if (matchIdxRef.current >= filtered.visible.length) {
        matchIdxRef.current = filtered.visible.length - 1;
      }
      vlog.setItems(filtered.visible, forceScrollBottom);
      setMetaText(t("rtt.linesCount", { shown: filtered.visible.length, total: all.length }));
    },
    [activeRing],
  );

  // Mount VirtualLogList once.
  useEffect(() => {
    const el = viewportRef.current;
    if (!el) return;
    const vlog = new VirtualLogList({
      viewport: el,
      onUserScrollChange: (pinned) => {
        if (!pinned) setPaused(true);
      },
    });
    vlogRef.current = vlog;
    return () => {
      vlogRef.current = null;
    };
  }, []);

  useEffect(() => {
    vlogRef.current?.setPaused(paused);
  }, [paused]);

  useEffect(() => {
    vlogRef.current?.setShowTimestamps(showTimestamps);
  }, [showTimestamps]);

  useEffect(() => {
    matchIdxRef.current = -1;
    syncView(false);
  }, [levelFilter, searchQuery, useRegex, selectedChannel, syncView]);

  // Sync parser select draft when selected channel or mounted operators change.
  const attachedOp =
    selectedChannel !== null ? findLiveOperatorForChannel(liveOperators, selectedChannel) : null;
  useEffect(() => {
    setParserDraft(attachedOp?.pluginId ?? "");
  }, [selectedChannel, attachedOp?.pluginId]);

  const ensureSubscribed = useCallback(
    (up: ChannelInfo[], ext: ExternalByteChannelInfo[]) => {
      for (const ch of up) {
        getOrCreateRing(ch.index);
        if (BINARY_DECODERS.has(ch.decoder.toLowerCase())) {
          if (!subBytesRef.current.has(ch.index)) {
            subBytesRef.current.add(ch.index);
            void client
              .call("source.subscribeBytes", { channels: [ch.index], fromStart: true })
              .catch(() => subBytesRef.current.delete(ch.index));
          }
        } else if (!subRttRef.current.has(ch.index)) {
          subRttRef.current.add(ch.index);
          void client
            .call("rtt.subscribe", { ch: ch.index })
            .catch(() => subRttRef.current.delete(ch.index));
        }
      }
      const newExt: number[] = [];
      for (const ch of ext) {
        getOrCreateRing(ch.channel);
        if (!subBytesRef.current.has(ch.channel)) {
          subBytesRef.current.add(ch.channel);
          newExt.push(ch.channel);
        }
      }
      if (newExt.length > 0) {
        void client
          .call("source.subscribeBytes", { channels: newExt, fromStart: true })
          .catch(() => {
            for (const c of newExt) subBytesRef.current.delete(c);
          });
      }
    },
    [client, getOrCreateRing],
  );

  const refresh = useCallback(async () => {
    if (!client.isConnected) {
      setStatusText(t("rtt.reconnecting"));
      setStatusIsError(true);
      return;
    }
    try {
      const [status, sessionStatus, chReply, sigReply, srcReply, plugReply] = await Promise.all([
        client.call<{ state: string; error: string | null }>("rtt.status"),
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

      const allCh = chReply.channels ?? [];
      const up = allCh.filter(isActiveRttUpChannel);
      const ext = srcReply.byteChannels ?? [];
      channelsRef.current = allCh;
      setAvailableUp(up);
      setExternalChannels(ext);
      setSignals(sigReply.signals ?? []);
      setPlugins(plugReply.plugins ?? []);
      setLiveOperators(plugReply.liveOperators ?? []);

      const hasExternal = ext.length > 0;
      const isErr =
        !hasExternal &&
        (Boolean(status.error) || status.state === "stopped" || status.state === "idle");
      const nextStatus =
        hasExternal && (status.state === "idle" || status.state === "stopped")
          ? t("rtt.extStreamsActive", { count: ext.length })
          : explainRttError(status.error, status.state, Boolean(sessionStatus.connected));
      setStatusText(nextStatus);
      setStatusIsError(isErr);

      ensureSubscribed(up, ext);
      if (selectedRef.current === null) {
        if (up.length > 0) setSelectedChannel(up[0].index);
        else if (ext.length > 0) setSelectedChannel(ext[0].channel);
      } else {
        syncView(false);
      }
    } catch {
      setStatusText(t("rtt.reconnecting"));
      setStatusIsError(true);
    }
  }, [client, ensureSubscribed, syncView, workspace]);

  // Subscribe to shared Client binary streams & reconnects (0 extra WebSockets).
  useEffect(() => {
    const offConn = client.subscribeConnection((ok) => {
      if (ok) {
        subRttRef.current.clear();
        subBytesRef.current.clear();
        for (const r of ringsRef.current.values()) r.markReconnectPending();
        void refresh();
      } else {
        setStatusText(t("rtt.reconnecting"));
        setStatusIsError(true);
      }
    });
    const offRtt = client.subscribeRtt((channel, data) => {
      const ring = getOrCreateRing(channel);
      const isActive = channel === selectedRef.current && !activeOperator();
      ring.appendBytes(data, isActive);
      if (isActive) syncView(false);
      else setUnreadTick((n) => n + 1);
    });
    const offBytes = client.subscribeBytes((frame) => {
      const ring = getOrCreateRing(frame.channel);
      const isActive = frame.channel === selectedRef.current && !activeOperator();
      const chInfo = channelsRef.current.find(
        (c) => c.direction === "up" && c.index === frame.channel,
      );
      const isBinRtt =
        frame.channel < 16 && Boolean(chInfo && BINARY_DECODERS.has(chInfo.decoder.toLowerCase()));
      if (isBinRtt) {
        ring.appendText(formatHexPreview(frame.data, frame.byteOffset), isActive);
      } else {
        ring.appendBytes(frame.data, isActive);
      }
      if (isActive) syncView(false);
      else setUnreadTick((n) => n + 1);
    });
    return () => {
      offConn();
      offRtt();
      offBytes();
    };
  }, [activeOperator, client, getOrCreateRing, refresh, syncView]);

  // Poll metadata & incremental parser overlays ONLY while Console surface is visible.
  useEffect(() => {
    if (!active) return;
    void refresh();
    const metaTimer = window.setInterval(() => {
      if (!document.hidden) void refresh();
    }, REFRESH_MS);
    const overlayTimer = window.setInterval(() => {
      if (document.hidden || !client.isConnected) return;
      const op = activeOperator();
      if (!op) return;
      const sinceSeq = parserCursorsRef.current.get(op.operatorId) ?? 0;
      void client
        .call<{ revision: number; overlays: LiveOverlayIncremental[] }>("source.derivedOverlays", {
          operatorId: op.operatorId,
          sinceSeq,
        })
        .then((res) => {
          const ov = res.overlays?.[0];
          if (!ov || ov.nextSeq <= sinceSeq) return;
          parserCursorsRef.current.set(op.operatorId, ov.nextSeq);
          const ring = getOrCreateParserRing(op.operatorId);
          let added = 0;
          for (const tbl of ov.tables ?? []) {
            for (const row of tbl.rows ?? []) {
              const line = formatDerivedRowAsLogLine(row, tbl.columns ?? []);
              const tsMs = row.tNs > 1e12 ? Math.round(row.tNs / 1e6) : Date.now();
              added += ring.appendText(`${line}\n`, true, tsMs);
            }
          }
          if (added > 0) syncView(false);
        })
        .catch(() => undefined);
    }, OVERLAY_POLL_MS);
    return () => {
      window.clearInterval(metaTimer);
      window.clearInterval(overlayTimer);
    };
  }, [active, activeOperator, client, getOrCreateParserRing, refresh, syncView]);

  const applyParser = async () => {
    if (selectedChannel === null) return;
    try {
      const existing = findLiveOperatorForChannel(liveOperators, selectedChannel);
      if (existing) {
        await client.call("plugin.detachLive", { operatorId: existing.operatorId });
      }
      if (parserDraft) {
        const plugin = plugins.find((p) => p.id === parserDraft);
        let trust = false;
        if (plugin && !plugin.trusted) {
          const ok = window.confirm(
            t("rtt.parser.confirmTrust", {
              name: plugin.name,
              id: plugin.id,
              digest: plugin.trustDigest.slice(0, 16),
            }),
          );
          if (!ok) return;
          trust = true;
        }
        const res = await client.call<LiveOperatorSummary>("plugin.attachLive", {
          pluginId: parserDraft,
          channel: selectedChannel,
          fromStart: true,
          trust,
          ...(trust ? { trustDigest: plugin?.trustDigest } : {}),
          ...(workspace ? { workspace } : {}),
        });
        parserRingsRef.current.delete(res.operatorId);
        parserCursorsRef.current.set(res.operatorId, 0);
      }
      await refresh();
      syncView(true);
    } catch (err) {
      setStatusText(err instanceof Error ? err.message : String(err));
      setStatusIsError(true);
    }
  };

  const exportLog = () => {
    const ring = activeRing();
    if (!ring || selectedChannel === null) return;
    const text = ring.exportPlainText(showTimestamps);
    const stamp = new Date().toISOString().replace(/[:.]/g, "-").slice(0, 19);
    const upInfo = availableUp.find((c) => c.index === selectedChannel);
    const extInfo = externalChannels.find((c) => c.channel === selectedChannel);
    const name = (upInfo?.name || extInfo?.name || `ch${selectedChannel}`).replace(
      /[^a-zA-Z0-9_-]/g,
      "_",
    );
    const filename = `stream-${name}-${stamp}.log`;
    if (window.parent && window.parent !== window) {
      window.parent.postMessage(
        {
          type: "haltd:save-export",
          requestId: exportReqIdRef.current++,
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
    window.setTimeout(() => URL.revokeObjectURL(url), 1000);
  };

  const parsers = plugins.filter(isByteStreamOperator);
  void unreadTick;

  const stepMatch = (delta: 1 | -1) => {
    const len = visibleLinesRef.current.length;
    if (len === 0) return;
    matchIdxRef.current =
      delta < 0
        ? matchIdxRef.current <= 0
          ? len - 1
          : matchIdxRef.current - 1
        : matchIdxRef.current < 0 || matchIdxRef.current >= len - 1
          ? 0
          : matchIdxRef.current + 1;
    setPaused(true);
    vlogRef.current?.setHighlightIndex(matchIdxRef.current);
  };

  const levelButtons: Array<{
    level: LevelFilter;
    label: string;
    titleKey: Parameters<typeof t>[0];
  }> = [
    { level: "all", label: t("rtt.levelAll"), titleKey: "rtt.levelAllTitle" },
    { level: "error", label: "Err", titleKey: "rtt.levelErrorTitle" },
    { level: "warn", label: "Warn", titleKey: "rtt.levelWarnTitle" },
    { level: "info", label: "Info", titleKey: "rtt.levelInfoTitle" },
    { level: "debug", label: "Dbg", titleKey: "rtt.levelDebugTitle" },
  ];

  const totalChannels = availableUp.length + externalChannels.length;

  return (
    <div class={`rtt-surface${compact ? " is-compact" : ""}`}>
      <div class="rtt-layout">
        <aside class="rtt-rail">
          <section class={`rtt-rail-section${availableUp.length > 0 ? " has-items" : ""}`}>
            <div class="rtt-rail-head">
              <span>{t("rtt.channelsHeading")}</span>
              <span class="badge mono">{availableUp.length}</span>
            </div>
            <div class="rtt-rail-list">
              {availableUp.length === 0 ? (
                <div class="rtt-rail-empty">{t("rtt.noChannels")}</div>
              ) : (
                availableUp.map((ch) => {
                  const unread =
                    ch.index === selectedChannel
                      ? 0
                      : (ringsRef.current.get(ch.index)?.unreadCount ?? 0);
                  const op = findLiveOperatorForChannel(liveOperators, ch.index);
                  return (
                    <button
                      key={`up-${ch.index}`}
                      type="button"
                      class={`rtt-ch-item${ch.index === selectedChannel ? " is-active" : ""}`}
                      onClick={() => setSelectedChannel(ch.index)}
                    >
                      <div class="rtt-ch-top">
                        <span class="rtt-ch-name mono">
                          #{ch.index} {ch.name || `ch${ch.index}`}
                        </span>
                        {op ? (
                          <span class="rtt-ch-badge mono">plugin</span>
                        ) : unread > 0 ? (
                          <span class="rtt-ch-unread mono">{unread > 999 ? "999+" : unread}</span>
                        ) : null}
                      </div>
                      <div class="rtt-ch-sub mono">
                        {op ? op.pluginId : ch.decoder} {ch.size} B
                        {ch.lost > 0 ? (
                          <span class="rtt-ch-lost"> {t("rtt.lostBytes", { lost: ch.lost })}</span>
                        ) : null}
                      </div>
                    </button>
                  );
                })
              )}
            </div>
          </section>

          <section class={`rtt-rail-section${externalChannels.length > 0 ? " has-items" : ""}`}>
            <div class="rtt-rail-head">
              <span>{t("rtt.extStreamsHeading")}</span>
              <span class="badge mono">{externalChannels.length}</span>
            </div>
            <div class="rtt-rail-list">
              {externalChannels.length === 0 ? (
                <div class="rtt-rail-empty">{t("rtt.extStreamsEmpty")}</div>
              ) : (
                externalChannels.map((ch) => {
                  const unread =
                    ch.channel === selectedChannel
                      ? 0
                      : (ringsRef.current.get(ch.channel)?.unreadCount ?? 0);
                  const op = findLiveOperatorForChannel(liveOperators, ch.channel);
                  return (
                    <button
                      key={`ext-${ch.channel}`}
                      type="button"
                      class={`rtt-ch-item${ch.channel === selectedChannel ? " is-active" : ""}`}
                      onClick={() => setSelectedChannel(ch.channel)}
                    >
                      <div class="rtt-ch-top">
                        <span class="rtt-ch-name mono">
                          #{ch.channel} {ch.name}
                        </span>
                        {op ? (
                          <span class="rtt-ch-badge mono">plugin</span>
                        ) : unread > 0 ? (
                          <span class="rtt-ch-unread mono">{unread > 999 ? "999+" : unread}</span>
                        ) : null}
                      </div>
                      <div class="rtt-ch-sub mono">
                        {op ? op.pluginId : ch.role} {ch.totalBytes} B
                      </div>
                    </button>
                  );
                })
              )}
            </div>
          </section>

          <section class={`rtt-rail-section${signals.length > 0 ? " has-items" : ""}`}>
            <div class="rtt-rail-head">
              <span>{t("rtt.signalsHeading")}</span>
              <span class="badge mono">{signals.length}</span>
            </div>
            <div class="rtt-rail-list">
              {signals.length === 0 ? (
                <div class="rtt-rail-empty">{t("rtt.noSignals")}</div>
              ) : (
                signals.map((sig) => (
                  <div key={sig.name} class="rtt-sig-row">
                    <span class="rtt-sig-name mono" title={sig.name}>
                      {sig.name}
                    </span>
                    <span class="rtt-sig-val mono">
                      {sig.value === null ? "—" : sig.value.toPrecision(5)}
                    </span>
                    <button
                      type="button"
                      class="mini-btn"
                      onClick={() => {
                        void (
                          sig.seriesId === null
                            ? client.call("rtt.plot", { rttSignal: sig.name })
                            : client.call("rtt.unplot", { seriesId: sig.seriesId })
                        )
                          .then(async () => {
                            await refresh();
                            onPlotChanged?.();
                          })
                          .catch((err) => {
                            setStatusText(String(err));
                            setStatusIsError(true);
                          });
                      }}
                    >
                      {t(sig.seriesId === null ? "rtt.addTimeline" : "rtt.removeTimeline")}
                    </button>
                  </div>
                ))
              )}
            </div>
          </section>

          <div class="rtt-rail-footer">
            <span class="badge mono">{totalChannels}</span>
            <span class="spacer" />
            <button
              type="button"
              class="mini-btn"
              title={t("tl.plugins.title")}
              onClick={onOpenPlugins}
            >
              {t("rtt.plugins")}
            </button>
          </div>
        </aside>

        <section class="rtt-main-pane">
          <div class="rtt-subtoolbar">
            <button
              type="button"
              class="mini-btn icon-only-mini"
              aria-pressed={paused}
              title={t(paused ? "rtt.resume" : "rtt.pause")}
              onClick={() => setPaused((v) => !v)}
            >
              <KitIcon path={paused ? CONSOLE_ICONS.play : CONSOLE_ICONS.pause} size={13} />
            </button>
            <button
              type="button"
              class="mini-btn"
              title={t("rtt.clear")}
              onClick={() => {
                activeRing()?.clear();
                matchIdxRef.current = -1;
                syncView(true);
              }}
            >
              {t("tl.axis.clear")}
            </button>
            <button
              type="button"
              class="mini-btn"
              aria-pressed={showTimestamps}
              title={t("rtt.timestamps")}
              onClick={() => setShowTimestamps((v) => !v)}
            >
              TS
            </button>

            <fieldset class="rtt-level-group" aria-label={t("rtt.levelGroup")}>
              {levelButtons.map((b) => (
                <button
                  key={b.level}
                  type="button"
                  class="rtt-level-btn"
                  aria-pressed={levelFilter === b.level}
                  title={t(b.titleKey)}
                  onClick={() => setLevelFilter(b.level)}
                >
                  {b.label}
                </button>
              ))}
            </fieldset>

            <div class="rtt-search-box">
              <KitIcon path={CONSOLE_ICONS.search} size={13} />
              <input
                type="text"
                class={regexError ? "is-invalid" : undefined}
                title={regexError ?? ""}
                placeholder={t("rtt.searchPlaceholder")}
                value={searchQuery}
                onInput={(e) => setSearchQuery((e.target as HTMLInputElement).value)}
              />
            </div>
            <button
              type="button"
              class="mini-btn mono"
              aria-pressed={useRegex}
              title={t("rtt.regexTitle")}
              onClick={() => setUseRegex((v) => !v)}
            >
              .*
            </button>
            <button
              type="button"
              class="mini-btn icon-only-mini"
              title={t("rtt.prevMatch")}
              onClick={() => stepMatch(-1)}
            >
              <KitIcon path={CONSOLE_ICONS.up} size={13} />
            </button>
            <button
              type="button"
              class="mini-btn icon-only-mini"
              title={t("rtt.nextMatch")}
              onClick={() => stepMatch(1)}
            >
              <KitIcon path={CONSOLE_ICONS.down} size={13} />
            </button>

            <span class="rtt-toolbar-sep" aria-hidden="true" />

            <select
              class="rtt-parser-select"
              aria-label={t("rtt.parserLabel")}
              title={t("rtt.parserLabel")}
              disabled={selectedChannel === null}
              value={parserDraft}
              onChange={(e) => setParserDraft((e.target as HTMLSelectElement).value)}
            >
              <option value="">{t("rtt.parser.builtin")}</option>
              {parsers.map((p) => (
                <option key={p.id} value={p.id}>
                  {p.name} ({p.id}){p.trusted ? "" : t("rtt.parser.untrusted")}
                </option>
              ))}
            </select>
            <button
              type="button"
              class="mini-btn"
              disabled={selectedChannel === null}
              onClick={() => void applyParser()}
            >
              {attachedOp ? t("rtt.parser.switchDetach") : t("rtt.parser.mount")}
            </button>

            <span class="spacer" />
            <button
              type="button"
              class="mini-btn"
              title={t("rtt.copy")}
              onClick={() => {
                const text = visibleLinesRef.current.map((l) => l.plain).join("\n");
                void navigator.clipboard?.writeText(text).then(() => {
                  setMetaText(t("rtt.copied", { count: visibleLinesRef.current.length }));
                });
              }}
            >
              Copy
            </button>
            <button type="button" class="mini-btn" title={t("rtt.export")} onClick={exportLog}>
              .log
            </button>
          </div>

          <div class="rtt-viewport-wrap">
            <div ref={viewportRef} class="rtt-viewport" role="log" aria-live="off" />
            {totalChannels === 0 ? (
              <div class="rtt-empty-overlay">
                <div class="rtt-empty-card">
                  <div class="rtt-empty-title">
                    <span class={`status-dot ${statusIsError ? "disconnected" : "connected"}`} />
                    <span>{statusText}</span>
                  </div>
                  <p class="rtt-empty-hint">{t("tl.preview.rtt")}</p>
                  <button type="button" class="mini-btn" onClick={onOpenPlugins}>
                    {t("rtt.plugins")}
                  </button>
                </div>
              </div>
            ) : null}
          </div>
        </section>
      </div>

      <footer class="rtt-statusbar">
        <span class="status-item">
          <span class={`status-dot ${statusIsError ? "disconnected" : "connected"}`} />
          <span id="state" class={statusIsError ? "rtt-status-err" : undefined}>
            {statusText}
          </span>
        </span>
        <span class={`status-item mono rtt-parser-status${attachedOp ? " is-active" : ""}`}>
          {attachedOp
            ? t("rtt.parser.active", {
                pluginId: attachedOp.pluginId,
                batches: attachedOp.batchesProcessed,
              })
            : t("rtt.parser.direct")}
        </span>
        {metaText ? <span class="status-item mono rtt-meta-count">{metaText}</span> : null}
        <span class="spacer" />
        <span class="status-item rtt-send-hint">{t("tl.preview.rtt")}</span>
      </footer>
    </div>
  );
}
