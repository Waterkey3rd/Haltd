import { operator } from "../operator";
import { RttSend } from "./RttSend";
/**
 * Declarative Preact Console Surface (SEGGER RTT + External Byte Streams UART/CAN)
 * sharing the single SPA `Client` WebSocket.
 */

import type { ComponentChildren } from "preact";
import { useCallback, useEffect, useRef, useState } from "preact/hooks";
import type { Client } from "../client";
import { t } from "../i18n";
import { IconBtn, KIT_ICONS, KitIcon } from "../kit/ui";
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

const BINARY_DECODERS = new Set(["struct", "systemview", "raw", "auto-struct"]);
const LEVELS: ReadonlyArray<[LevelFilter, string | null, Parameters<typeof t>[0]]> = [
  ["all", null, "rtt.levelAllTitle"],
  ["error", "Err", "rtt.levelErrorTitle"],
  ["warn", "Warn", "rtt.levelWarnTitle"],
  ["info", "Info", "rtt.levelInfoTitle"],
  ["debug", "Dbg", "rtt.levelDebugTitle"],
];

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

const getRing = <K,>(map: Map<K, LineRing>, key: K): LineRing => {
  let r = map.get(key);
  if (!r) {
    r = new LineRing();
    map.set(key, r);
  }
  return r;
};

const RailSection = (p: {
  title: string;
  count: number;
  empty: string;
  children: ComponentChildren;
}) => (
  <section class={`ui-col rtt-rail-section${p.count > 0 ? " has-items" : ""}`}>
    <div class="ui-row rtt-rail-head">
      <span>{p.title}</span>
      <span class="badge mono">{p.count}</span>
    </div>
    <div class="rtt-rail-list">
      {p.count === 0 ? <div class="rtt-rail-empty">{p.empty}</div> : p.children}
    </div>
  </section>
);

const ChannelRow = (p: {
  id: number;
  name: string;
  sub: string;
  lost?: number;
  active: boolean;
  op: LiveOperatorSummary | null;
  unread: number;
  onSelect: () => void;
}) => (
  <button type="button" class={`rtt-ch-item${p.active ? " is-active" : ""}`} onClick={p.onSelect}>
    <div class="ui-row" style="justify-content:space-between">
      <span class="trunc mono rtt-ch-name">
        #{p.id} {p.name}
      </span>
      {p.op ? (
        <span class="ui-pill info mono" style="font-size:10px;padding:0 4px">
          plugin
        </span>
      ) : p.unread > 0 ? (
        <span class="rtt-ch-unread mono">{p.unread > 999 ? "999+" : p.unread}</span>
      ) : null}
    </div>
    <div class="muted mono" style="font-size:10.5px">
      {p.sub}
      {p.lost && p.lost > 0 ? (
        <span class="rtt-err"> {t("rtt.lostBytes", { lost: p.lost })}</span>
      ) : null}
    </div>
  </button>
);

export function ConsoleSurface({
  client,
  active,
  workspace,
  localeTick,
  compact,
  onOpenPlugins,
  onPlotChanged,
}: ConsoleSurfaceProps) {
  void localeTick;
  const [status, setStatus] = useState({ text: t("rtt.connecting"), err: false });
  const [upCh, setUpCh] = useState<ChannelInfo[]>([]);
  const [extCh, setExtCh] = useState<ExternalByteChannelInfo[]>([]);
  const [signals, setSignals] = useState<SignalInfo[]>([]);
  const [plugins, setPlugins] = useState<PluginSummaryInfo[]>([]);
  const [liveOps, setLiveOps] = useState<LiveOperatorSummary[]>([]);
  const [selected, setSelected] = useState<number | null>(null);
  const [parserDraft, setParserDraft] = useState("");
  const [paused, setPaused] = useState(false);
  const [showTs, setShowTs] = useState(false);
  const [level, setLevel] = useState<LevelFilter>("all");
  const [query, setQuery] = useState("");
  const [regex, setRegex] = useState(false);
  const [regexErr, setRegexErr] = useState<string | null>(null);
  const [metaText, setMetaText] = useState("");
  const [, setUnreadTick] = useState(0);

  const vpRef = useRef<HTMLDivElement>(null);
  const vlogRef = useRef<VirtualLogList | null>(null);
  const rings = useRef(new Map<number, LineRing>());
  const opRings = useRef(new Map<string, LineRing>());
  const opCursors = useRef(new Map<string, number>());
  const subRtt = useRef(new Set<number>());
  const subBytes = useRef(new Set<number>());
  const visLines = useRef<LogLine[]>([]);
  const matchIdx = useRef(-1);
  const exportReq = useRef(1);
  const allChRef = useRef<ChannelInfo[]>([]);
  const opsRef = useRef<LiveOperatorSummary[]>([]);
  const selRef = useRef<number | null>(null);
  const fltRef = useRef({ level, query, regex });
  selRef.current = selected;
  opsRef.current = liveOps;
  fltRef.current = { level, query, regex };

  const activeOp = useCallback(
    () =>
      selRef.current === null ? null : findLiveOperatorForChannel(opsRef.current, selRef.current),
    [],
  );
  const activeRing = useCallback(() => {
    const ch = selRef.current;
    if (ch === null) return null;
    const op = activeOp();
    return op ? getRing(opRings.current, op.operatorId) : getRing(rings.current, ch);
  }, [activeOp]);

  const syncView = useCallback(
    (forceBottom = false) => {
      const vlog = vlogRef.current;
      const ring = activeRing();
      if (!vlog || !ring || selRef.current === null) {
        visLines.current = [];
        vlog?.setItems([], true);
        setMetaText("");
        setRegexErr(null);
        return;
      }
      ring.markRead();
      const all = ring.snapshot();
      const res = filterLogLines(all, fltRef.current);
      setRegexErr(res.regexError ?? null);
      visLines.current = res.visible;
      if (matchIdx.current >= res.visible.length) matchIdx.current = res.visible.length - 1;
      vlog.setItems(res.visible, forceBottom);
      setMetaText(t("rtt.linesCount", { shown: res.visible.length, total: all.length }));
    },
    [activeRing],
  );

  useEffect(() => {
    const el = vpRef.current;
    if (!el) return;
    vlogRef.current = new VirtualLogList({
      viewport: el,
      onUserScrollChange: (pinned) => !pinned && setPaused(true),
    });
    return () => {
      vlogRef.current = null;
    };
  }, []);
  useEffect(() => vlogRef.current?.setPaused(paused), [paused]);
  useEffect(() => vlogRef.current?.setShowTimestamps(showTs), [showTs]);
  useEffect(() => {
    matchIdx.current = -1;
    syncView(false);
  }, [level, query, regex, selected, syncView]);

  const attachedOp = selected !== null ? findLiveOperatorForChannel(liveOps, selected) : null;
  useEffect(() => setParserDraft(attachedOp?.pluginId ?? ""), [selected, attachedOp?.pluginId]);

  const refresh = useCallback(async () => {
    if (!client.isConnected) return setStatus({ text: t("rtt.reconnecting"), err: true });
    try {
      const [st, sess, chRep, sigRep, srcRep, plugRep] = await Promise.all([
        client.call<{ state: string; error: string | null }>("rtt.status"),
        client.call<{ connected?: boolean }>("session.status").catch(() => ({ connected: false })),
        client.call<{ channels: ChannelInfo[] }>("rtt.channels"),
        client.call<{ signals: SignalInfo[] }>("rtt.signals"),
        client
          .call<{ byteChannels: ExternalByteChannelInfo[] }>("source.list")
          .catch(() => ({ byteChannels: [] })),
        client
          .call<{ plugins: PluginSummaryInfo[]; liveOperators: LiveOperatorSummary[] }>(
            "plugin.list",
            workspace ? { workspace } : {},
          )
          .catch(() => ({ plugins: [], liveOperators: [] })),
      ]);
      const allCh = chRep.channels ?? [];
      const up = allCh.filter(isActiveRttUpChannel);
      const ext = srcRep.byteChannels ?? [];
      allChRef.current = allCh;
      setUpCh(up);
      setExtCh(ext);
      setSignals(sigRep.signals ?? []);
      setPlugins(plugRep.plugins ?? []);
      setLiveOps(plugRep.liveOperators ?? []);

      const idle = st.state === "idle" || st.state === "stopped";
      setStatus({
        err: !ext.length && (Boolean(st.error) || idle),
        text:
          ext.length && idle
            ? t("rtt.extStreamsActive", { count: ext.length })
            : explainRttError(st.error, st.state, Boolean(sess.connected)),
      });

      const needBytes: number[] = [];
      for (const ch of up) {
        getRing(rings.current, ch.index);
        if (BINARY_DECODERS.has(ch.decoder.toLowerCase())) {
          if (!subBytes.current.has(ch.index)) {
            subBytes.current.add(ch.index);
            needBytes.push(ch.index);
          }
        } else if (!subRtt.current.has(ch.index)) {
          subRtt.current.add(ch.index);
          void client
            .call("rtt.subscribe", { ch: ch.index })
            .catch(() => subRtt.current.delete(ch.index));
        }
      }
      for (const ch of ext) {
        getRing(rings.current, ch.channel);
        if (!subBytes.current.has(ch.channel)) {
          subBytes.current.add(ch.channel);
          needBytes.push(ch.channel);
        }
      }
      if (needBytes.length) {
        void client
          .call("source.subscribeBytes", { channels: needBytes, fromStart: true })
          .catch(() => {
            for (const c of needBytes) subBytes.current.delete(c);
          });
      }
      if (selRef.current === null) {
        if (up.length) setSelected(up[0].index);
        else if (ext.length) setSelected(ext[0].channel);
      } else syncView(false);
    } catch {
      setStatus({ text: t("rtt.reconnecting"), err: true });
    }
  }, [client, syncView, workspace]);

  useEffect(() => {
    const offConn = client.subscribeConnection((ok) => {
      if (ok) {
        subRtt.current.clear();
        subBytes.current.clear();
        for (const r of rings.current.values()) r.markReconnectPending();
        void refresh();
      } else setStatus({ text: t("rtt.reconnecting"), err: true });
    });
    const onData = (ch: number, push: (ring: LineRing, isActive: boolean) => void) => {
      const isAct = ch === selRef.current && !activeOp();
      push(getRing(rings.current, ch), isAct);
      if (isAct) syncView(false);
      else setUnreadTick((n) => n + 1);
    };
    const offRtt = client.subscribeRtt((ch, data) => onData(ch, (r, a) => r.appendBytes(data, a)));
    const offBytes = client.subscribeBytes((f) =>
      onData(f.channel, (r, a) => {
        const ch = allChRef.current.find((c) => c.direction === "up" && c.index === f.channel);
        r.beginChunk(f.byteOffset, f.data.length, Boolean(f.flags & 4));
        if (ch && BINARY_DECODERS.has(ch.decoder.toLowerCase()))
          r.appendText(formatHexPreview(f.data, f.byteOffset), a);
        else r.appendBytes(f.data, a);
      }),
    );
    return () => {
      offConn();
      offRtt();
      offBytes();
    };
  }, [activeOp, client, refresh, syncView]);

  useEffect(() => {
    if (!active) return;
    void refresh();
    const tMeta = window.setInterval(() => !document.hidden && void refresh(), 650);
    const tOv = window.setInterval(() => {
      const op = activeOp();
      if (document.hidden || !client.isConnected || !op) return;
      const sinceSeq = opCursors.current.get(op.operatorId) ?? 0;
      void client
        .call<{ overlays: LiveOverlayIncremental[] }>("source.derivedOverlays", {
          operatorId: op.operatorId,
          sinceSeq,
        })
        .then((res) => {
          const ov = res.overlays?.[0];
          if (!ov || ov.nextSeq <= sinceSeq) return;
          opCursors.current.set(op.operatorId, ov.nextSeq);
          const ring = getRing(opRings.current, op.operatorId);
          let added = 0;
          for (const tbl of ov.tables ?? []) {
            for (const row of tbl.rows ?? []) {
              const tsMs = row.tNs > 1e12 ? Math.round(row.tNs / 1e6) : Date.now();
              added += ring.appendText(
                `${formatDerivedRowAsLogLine(row, tbl.columns ?? [])}\n`,
                true,
                tsMs,
              );
            }
          }
          if (added > 0) syncView(false);
        })
        .catch(() => undefined);
    }, 180);
    return () => {
      window.clearInterval(tMeta);
      window.clearInterval(tOv);
    };
  }, [active, activeOp, client, refresh, syncView]);

  const applyParser = async () => {
    if (selected === null) return;
    try {
      const existing = findLiveOperatorForChannel(liveOps, selected);
      if (existing) await client.call("plugin.detachLive", { operatorId: existing.operatorId });
      if (parserDraft) {
        const plugin = plugins.find((p) => p.id === parserDraft);
        let trust = false;
        if (plugin && !plugin.trusted) {
          if (
            !window.confirm(
              t("rtt.parser.confirmTrust", {
                name: plugin.name,
                id: plugin.id,
                digest: plugin.trustDigest.slice(0, 16),
              }),
            )
          )
            return;
          trust = true;
        }
        const res = await client.call<LiveOperatorSummary>("plugin.attachLive", {
          pluginId: parserDraft,
          channel: selected,
          fromStart: true,
          trust,
          ...(trust ? { trustDigest: plugin?.trustDigest } : {}),
          ...(workspace ? { workspace } : {}),
        });
        opRings.current.delete(res.operatorId);
        opCursors.current.set(res.operatorId, 0);
      }
      await refresh();
      syncView(true);
    } catch (err) {
      setStatus({ text: err instanceof Error ? err.message : String(err), err: true });
    }
  };

  const exportLog = () => {
    const ring = activeRing();
    if (!ring || selected === null) return;
    const text = ring.exportPlainText(showTs);
    const stamp = new Date().toISOString().replace(/[:.]/g, "-").slice(0, 19);
    const rawName =
      upCh.find((c) => c.index === selected)?.name ||
      extCh.find((c) => c.channel === selected)?.name ||
      `ch${selected}`;
    const filename = `stream-${rawName.replace(/[^a-zA-Z0-9_-]/g, "_")}-${stamp}.log`;
    if (window.parent && window.parent !== window) {
      return window.parent.postMessage(
        {
          type: "haltd:save-export",
          requestId: exportReq.current++,
          kind: "log",
          defaultFilename: filename,
          textContent: text,
        },
        "*",
      );
    }
    const url = URL.createObjectURL(new Blob([text], { type: "text/plain;charset=utf-8" }));
    Object.assign(document.createElement("a"), { href: url, download: filename }).click();
    window.setTimeout(() => URL.revokeObjectURL(url), 1000);
  };

  const stepMatch = (delta: 1 | -1) => {
    const len = visLines.current.length;
    if (!len) return;
    matchIdx.current =
      delta < 0
        ? matchIdx.current <= 0
          ? len - 1
          : matchIdx.current - 1
        : matchIdx.current < 0 || matchIdx.current >= len - 1
          ? 0
          : matchIdx.current + 1;
    setPaused(true);
    vlogRef.current?.setHighlightIndex(matchIdx.current);
  };

  const parsers = plugins.filter(isByteStreamOperator);
  const totalCh = upCh.length + extCh.length;

  return (
    <div class={`ui-col rtt-surface${compact ? " is-compact" : ""}`}>
      <div class="rtt-layout">
        <aside class="ui-col rtt-rail">
          <RailSection
            title={t("rtt.channelsHeading")}
            count={upCh.length}
            empty={t("rtt.noChannels")}
          >
            {upCh.map((ch) => {
              const op = findLiveOperatorForChannel(liveOps, ch.index);
              return (
                <ChannelRow
                  key={`up-${ch.index}`}
                  id={ch.index}
                  name={ch.name || `ch${ch.index}`}
                  sub={`${op ? op.pluginId : ch.decoder} ${ch.size} B`}
                  lost={ch.lost}
                  active={ch.index === selected}
                  op={op}
                  unread={
                    ch.index === selected ? 0 : (rings.current.get(ch.index)?.unreadCount ?? 0)
                  }
                  onSelect={() => setSelected(ch.index)}
                />
              );
            })}
          </RailSection>

          <RailSection
            title={t("rtt.extStreamsHeading")}
            count={extCh.length}
            empty={t("rtt.extStreamsEmpty")}
          >
            {extCh.map((ch) => {
              const op = findLiveOperatorForChannel(liveOps, ch.channel);
              return (
                <ChannelRow
                  key={`ext-${ch.channel}`}
                  id={ch.channel}
                  name={ch.name}
                  sub={`${op ? op.pluginId : ch.role} ${ch.totalBytes} B`}
                  active={ch.channel === selected}
                  op={op}
                  unread={
                    ch.channel === selected ? 0 : (rings.current.get(ch.channel)?.unreadCount ?? 0)
                  }
                  onSelect={() => setSelected(ch.channel)}
                />
              );
            })}
          </RailSection>

          <RailSection
            title={t("rtt.signalsHeading")}
            count={signals.length}
            empty={t("rtt.noSignals")}
          >
            {signals.map((sig) => (
              <div key={sig.name} class="rtt-sig-grid">
                <span class="trunc mono" title={sig.name}>
                  {sig.name}
                </span>
                <span class="muted mono" style="font-size:11px">
                  {sig.value === null ? "—" : sig.value.toPrecision(5)}
                </span>
                <button
                  type="button"
                  class="mini-btn"
                  onClick={() =>
                    void (
                      sig.seriesId === null
                        ? client.call("rtt.plot", { rttSignal: sig.name })
                        : client.call("rtt.unplot", { seriesId: sig.seriesId })
                    )
                      .then(async () => {
                        await refresh();
                        onPlotChanged?.();
                      })
                      .catch((err) => setStatus({ text: String(err), err: true }))
                  }
                >
                  {t(sig.seriesId === null ? "rtt.addTimeline" : "rtt.removeTimeline")}
                </button>
              </div>
            ))}
          </RailSection>

          <div class="ui-row rtt-rail-footer">
            <span class="badge mono">{totalCh}</span>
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

        <section class="ui-col rtt-main-pane">
          <div class="ui-row rtt-subtoolbar">
            <IconBtn
              icon={paused ? KIT_ICONS.play : KIT_ICONS.pause}
              size={13}
              active={paused}
              title={t(paused ? "rtt.resume" : "rtt.pause")}
              onClick={() => setPaused((v) => !v)}
            />
            <button
              type="button"
              class="mini-btn"
              title={t("rtt.clear")}
              onClick={() => {
                activeRing()?.clear();
                matchIdx.current = -1;
                syncView(true);
              }}
            >
              {t("tl.axis.clear")}
            </button>
            <button
              type="button"
              class="mini-btn"
              aria-pressed={showTs}
              title={t("rtt.timestamps")}
              onClick={() => setShowTs((v) => !v)}
            >
              TS
            </button>

            <fieldset class="ui-seg" style="margin:0;padding:0" aria-label={t("rtt.levelGroup")}>
              {LEVELS.map(([lvl, lbl, tipKey]) => (
                <button
                  key={lvl}
                  type="button"
                  aria-pressed={level === lvl}
                  title={t(tipKey)}
                  onClick={() => setLevel(lvl)}
                >
                  {lbl ?? t("rtt.levelAll")}
                </button>
              ))}
            </fieldset>

            <div class="ui-search" style="height:24px">
              <KitIcon path={KIT_ICONS.search} size={13} />
              <input
                type="text"
                style="width:160px"
                class={regexErr ? "rtt-err" : undefined}
                title={regexErr ?? ""}
                placeholder={t("rtt.searchPlaceholder")}
                value={query}
                onInput={(e) => setQuery((e.target as HTMLInputElement).value)}
              />
            </div>
            <button
              type="button"
              class="mini-btn mono"
              aria-pressed={regex}
              title={t("rtt.regexTitle")}
              onClick={() => setRegex((v) => !v)}
            >
              .*
            </button>
            <IconBtn
              icon={KIT_ICONS.chevronUp}
              size={13}
              title={t("rtt.prevMatch")}
              onClick={() => stepMatch(-1)}
            />
            <IconBtn
              icon={KIT_ICONS.chevronDown}
              size={13}
              title={t("rtt.nextMatch")}
              onClick={() => stepMatch(1)}
            />

            <span class="rtt-toolbar-sep" aria-hidden="true" />
            <select
              class="rtt-parser-select"
              aria-label={t("rtt.parserLabel")}
              disabled={selected === null}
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
              disabled={selected === null}
              onClick={() => void applyParser()}
            >
              {attachedOp ? t("rtt.parser.switchDetach") : t("rtt.parser.mount")}
            </button>

            <span class="spacer" />
            <button
              type="button"
              class="mini-btn"
              title={t("rtt.copy")}
              onClick={() =>
                void navigator.clipboard
                  ?.writeText(visLines.current.map((l) => l.plain).join("\n"))
                  .then(() => setMetaText(t("rtt.copied", { count: visLines.current.length })))
              }
            >
              Copy
            </button>
            <button type="button" class="mini-btn" title={t("rtt.export")} onClick={exportLog}>
              .log
            </button>
          </div>

          <div class="ui-col rtt-viewport-wrap">
            <div ref={vpRef} class="rtt-viewport" role="log" aria-live="off" />
            {totalCh === 0 && (
              <div class="rtt-empty-overlay">
                <div class="ui-col rtt-empty-card">
                  <div
                    class="ui-row"
                    style="font-size:12.5px;font-weight:500;color:var(--text-strong)"
                  >
                    <span class={`status-dot ${status.err ? "disconnected" : "connected"}`} />
                    <span>{status.text}</span>
                  </div>
                  <p class="muted" style="margin:0;font-size:11.5px;line-height:1.45">
                    {t("tl.preview.rtt")}
                  </p>
                  <button type="button" class="mini-btn" onClick={onOpenPlugins}>
                    {t("rtt.plugins")}
                  </button>
                </div>
              </div>
            )}
          </div>
          <RttSend client={client} />
        </section>
      </div>

      <footer class="ui-row rtt-statusbar">
        <span class="status-item">
          <span class={`status-dot ${status.err ? "disconnected" : "connected"}`} />
          <span id="state" class={status.err ? "rtt-err" : undefined}>
            {status.text}
          </span>
        </span>
        <span class={`status-item mono${attachedOp ? " rtt-op-active" : ""}`}>
          {attachedOp
            ? t("rtt.parser.active", {
                pluginId: attachedOp.pluginId,
                batches: attachedOp.batchesProcessed,
              })
            : t("rtt.parser.direct")}
        </span>
        {metaText && <span class="status-item mono">{metaText}</span>}
        <span class="spacer" />
        {!operator.value && <span class="status-item trunc">{t("tl.preview.rtt")}</span>}
      </footer>
    </div>
  );
}
