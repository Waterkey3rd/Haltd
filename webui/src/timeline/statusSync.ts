/**
 * Headless daemon status polling, clock sync, and WebSocket event dispatcher.
 * Emits reactive updates to callbacks / signals with zero direct DOM manipulation.
 */

import type { RunStatus } from "../captureClient";
import {
  type Client,
  EVENT_DISCONNECTED,
  EVENT_FAULT,
  EVENT_HALTED,
  EVENT_RELOAD,
  EVENT_RESET,
  EVENT_RESUMED,
  type TimelineEvent,
} from "../client";
import { t } from "../i18n";
import type { BrokerStatus } from "../protocol";
import { controlResult, phaseWarning } from "./brokerControl";
import { draftSignals, editDraft } from "./planDraft";
import type { SessionBannerOpts } from "./recordingUi";
import { isDraftSeries, shouldStopFollowOnDisconnect } from "./seriesSource";
import { NS, nowSeconds, type RttSignalInfo, type TimelineState } from "./state";
import { formatRateHz, type RateReply, stopFollowing } from "./toolbar";

interface StatsReply {
  hss: { records: number; lost: number; skipped?: number; bytes?: number };
  poll?: { cycles: number; errors: number };
}

export type ConnectionTone = "connected" | "disconnected" | "reconnecting";

export interface StatusSyncDeps {
  readonly client: Client;
  readonly state: TimelineState;
  getPendingOpenTarget(): string | null;
  consumePendingOpenTarget(): string | null;
  syncSourceDropdown?(): void;
  refreshRecordingsList(): Promise<void>;
  showSessionBanner(opts: SessionBannerOpts): void;
  openRecordingSource(target: string): Promise<void>;
  loadSeries(): Promise<void>;
  requestRefresh(): void;
  resetStreamRenderEnd(): void;
  wakeScheduler(): void;
  openExportPopover(): void;
  refreshPresetsFromServer(): Promise<void> | undefined;
  renderRttSignals?(): void;
  onStatusSynced?(deviceLabel?: string): void;
  onConnectionChanged?(text: string, status: ConnectionTone): void;
  onRatesChanged?(text: string, title: string): void;
  onRateReply?(rate: RateReply): void;
  onRecordChanged?(active: boolean): void;
  onFollowChanged?(): void;
  onEventsChanged?(): void;
  onMeasureText?(text: string): void;
}

export interface StatusSyncController {
  applyEvent(event: TimelineEvent): void;
  refreshStatus(): Promise<void>;
  startSession(): Promise<void>;
  wireClientEvents(): void;
}

const MARKER_EVENTS = new Set<number>([EVENT_RESET, EVENT_RELOAD, EVENT_FAULT, EVENT_DISCONNECTED]);

function computeRatesSummary(
  state: TimelineState,
  lost: number,
  skipped: number,
): { text: string; title: string } {
  const hw = state.series.filter((s) => s.actualMode === "hss" || s.actualMode === "probe-timed");
  const poll = state.series.filter((s) => s.actualMode === "poll");
  const rtt = state.series.filter((s) => s.actualMode === "rtt").length;
  const parts: string[] = [];
  if (hw.length > 0) {
    const label = hw.some((s) => s.actualMode === "probe-timed") ? "HW" : "HSS";
    const rate = hw[0]?.rateHz ? formatRateHz(Math.round(hw[0].rateHz)) : "0 Hz";
    parts.push(
      `${label} ${hw.length} @ ${rate} (${skipped > 0 ? `skip ${skipped}, ` : ""}drop ${lost})`,
    );
  }
  if (poll.length > 0) {
    parts.push(`Poll ${poll.length} @ ${formatRateHz(Math.round(poll[0]?.rateHz ?? 0))}`);
  }
  if (rtt > 0) parts.push(`RTT ${rtt}`);
  return {
    text: parts.join(" │ "),
    title: skipped > 0 ? t("tl.status.skipTip") : lost > 0 ? t("tl.status.dropTip") : "",
  };
}

export function createStatusSync(deps: StatusSyncDeps): StatusSyncController {
  const { client, state } = deps;
  let lastMaxRateHz: number | null = null;

  const setConn = (text: string, status: ConnectionTone) =>
    deps.onConnectionChanged?.(text, status);
  const applyRate = (rate: RateReply) => {
    state.sampleRateHz = rate.rateHz;
    deps.onRateReply?.(rate);
  };
  const setRec = (active: boolean) => {
    state.recording = active;
    deps.onRecordChanged?.(active);
  };

  function applyEvent(event: TimelineEvent): void {
    const seconds = event.t / NS;
    if (seconds > 0 && (state.historyStart === 0 || seconds < state.historyStart)) {
      state.historyStart = Math.max(0, seconds);
    }
    state.allEvents.push({ ...event, t: seconds });
    if (state.allEvents.length > 200) state.allEvents.shift();

    if (event.kind === EVENT_HALTED) {
      state.halts.push({ from: seconds, to: null });
      if (state.followLive) {
        state.viewEnd = seconds;
        deps.requestRefresh();
      }
    } else if (event.kind === EVENT_RESUMED) {
      const open = state.halts[state.halts.length - 1];
      if (open && open.to === null) open.to = seconds;
      state.clockPll.reset();
      if (state.followLive) deps.wakeScheduler();
    } else if (MARKER_EVENTS.has(event.kind)) {
      state.markers.push({ t: seconds, kind: event.kind, detail: event.detail });
      if (event.kind === EVENT_DISCONNECTED && shouldStopFollowOnDisconnect(state)) {
        stopFollowing(state, deps.onFollowChanged);
      }
    }
    deps.onEventsChanged?.();
  }

  async function refreshStatus(): Promise<void> {
    if (typeof document !== "undefined" && document.hidden) return;
    const recSeqBefore = state.recordActionSeq;
    try {
      const status = await client.call<{
        nowNs: number;
        connected: boolean;
        device?: string;
        speedKhz?: number;
        capabilities?: { maxSampleRateHz?: number };
      }>("session.status");

      const capMaxHz = status.capabilities?.maxSampleRateHz ?? null;
      if (capMaxHz !== lastMaxRateHz || status.connected !== state.lastConnectedTarget) {
        lastMaxRateHz = capMaxHz;
        await client.call<RateReply>("timeline.rate").then(applyRate, () => {});
      }

      const estimate = nowSeconds(state);
      const reported = status.nowNs / NS;
      const drift = Math.abs(estimate - reported);
      if (state.serverNow === 0 || drift > 0.25) {
        state.serverNow = reported;
        state.serverNowAt = performance.now();
      } else if (drift > 0.002) {
        state.serverNow = estimate + (reported - estimate) * 0.2;
        state.serverNowAt = performance.now();
      }

      const run = await client.call<RunStatus>("run.status");
      if (recSeqBefore === state.recordActionSeq && !state.previewBusy) {
        const runId = run.active ? (run.runId ?? undefined) : undefined;
        if (state.previewRunId !== runId) {
          if (!runId) void deps.refreshRecordingsList();
          state.previewRunId = runId;
          state.recordingStartedAt = runId ? nowSeconds(state) : null;
          await deps.loadSeries();
        }
        state.recordingSamples = run.summary?.totalSamples ?? 0;
        state.recordingDropped =
          run.summary?.sources.reduce((n, s) => n + s.recorderDropped, 0) ?? 0;
        setRec(!!runId);
      }

      const prevConnected = state.lastConnectedTarget;
      state.lastConnectedTarget = status.connected;
      if (status.connected) {
        setConn(`${status.device} @ ${(status.speedKhz ?? 0) / 1000} MHz`, "connected");
        deps.onStatusSynced?.(status.device ?? "");
        if (!prevConnected && !state.offlineView) {
          state.followLive = true;
          state.clockPll.reset();
          deps.onFollowChanged?.();
          if (!state.previewRunId && !state.previewBusy) {
            const queued = draftSignals(state);
            if (state.planDraft?.some(isDraftSeries) && queued.length > 0) {
              await editDraft(client, state, queued, state.sampleRateHz || 1000).catch(() => {});
            }
            await deps.loadSeries();
            if (state.series.length === 0) await deps.refreshPresetsFromServer();
          }
          deps.wakeScheduler();
        }
      } else {
        if (!state.offlineView && shouldStopFollowOnDisconnect(state) && state.series.length > 0) {
          stopFollowing(state, deps.onFollowChanged);
          if (prevConnected) {
            deps.showSessionBanner({
              variant: "warn",
              badge: t("tl.banner.disconnectedBadge"),
              text: t("tl.banner.sessionStopped", { seg: "" }),
              secondaryLabel: t("tl.recBanner.csv"),
              onSecondary: () => deps.openExportPopover(),
            });
          }
        }
        setConn(t("tl.status.disconnected"), "disconnected");
        deps.onStatusSynced?.("");
      }

      const pending = state.pendingControl;
      const snapshot = await client.call<BrokerStatus>("broker.status");
      const warning = phaseWarning(snapshot);
      if (warning) setConn(warning, "disconnected");
      if (pending && state.pendingControl === pending) {
        const result = controlResult(snapshot, pending);
        deps.onMeasureText?.(t(`tl.preview.${result}`, { id: pending.approvalId }));
        if (result !== "pending") state.pendingControl = undefined;
      }
      deps.onFollowChanged?.();

      const stats = await client.call<StatsReply>("session.stats").catch(() => null);
      const summary = computeRatesSummary(state, stats?.hss.lost ?? 0, stats?.hss.skipped ?? 0);
      deps.onRatesChanged?.(summary.text, summary.title);
    } catch {
      setConn(t("tl.status.reconnecting"), "reconnecting");
    }
  }

  async function startSession(): Promise<void> {
    deps.resetStreamRenderEnd();
    state.streamBuffer.clear();
    state.clockPll.reset();
    const reply = await client.call<{ events: TimelineEvent[] }>("events.query", {});
    state.halts = [];
    state.markers = [];
    state.allEvents = [];
    reply.events.forEach(applyEvent);
    await refreshStatus();
    applyRate(await client.call<RateReply>("timeline.rate"));
    await deps.refreshPresetsFromServer();
    await deps.refreshRecordingsList();
    await deps.loadSeries();
    const target = deps.getPendingOpenTarget() ? deps.consumePendingOpenTarget() : null;
    if (target) await deps.openRecordingSource(target);
  }

  function wireClientEvents(): void {
    client.onSamples = (batches) => {
      if (state.offlineView) return;
      state.streamBuffer.appendBatches(batches);
      if (state.followLive) deps.wakeScheduler();
    };
    client.onEvent = (event) => {
      if (state.offlineView) return;
      applyEvent(event);
      if (event.kind === EVENT_RELOAD) {
        state.followLive = true;
        state.clockPll.reset();
        deps.onFollowChanged?.();
      }
      if (
        event.kind !== EVENT_HALTED &&
        event.kind !== EVENT_RESUMED &&
        event.kind !== EVENT_DISCONNECTED
      ) {
        void deps.loadSeries();
      }
    };
    client.onIdentityError = (msg) => setConn(msg, "disconnected");
    client.onConnection = (connected) => {
      if (!connected) {
        state.pendingControl = undefined;
        state.previewRunId = undefined;
        return setConn(t("tl.status.reconnecting"), "reconnecting");
      }
      void startSession();
    };
    client.onDisconnected = (note) => {
      if (state.offlineView) return;
      if (shouldStopFollowOnDisconnect(state)) stopFollowing(state, deps.onFollowChanged);
      deps.showSessionBanner({
        variant: "warn",
        badge: t("tl.banner.probeDisconnectedBadge"),
        text: t("tl.banner.probeText", {
          reason: note.reason,
          summary: t("tl.banner.probeInMemory"),
        }),
        secondaryLabel: t("tl.recBanner.csv"),
        onSecondary: () => deps.openExportPopover(),
      });
      void deps.refreshRecordingsList();
    };
  }

  return { applyEvent, refreshStatus, startSession, wireClientEvents };
}

export function pollRttSignals(client: Client, state: TimelineState, onUpdated: () => void): void {
  if (!client || (typeof document !== "undefined" && document.hidden)) return;
  void client
    .call<{ signals: RttSignalInfo[] }>("rtt.signals")
    .then((res) => {
      state.rttSignals = res.signals ?? [];
      onUpdated();
    })
    .catch(() => undefined);
}
