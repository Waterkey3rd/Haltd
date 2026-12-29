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
import { spanSeconds } from "./math";
import { draftSignals, editDraft } from "./planDraft";
import type { SessionBannerOpts } from "./recordingUi";
import { isDraftSeries, shouldStopFollowOnDisconnect } from "./seriesSource";
import { NS, nowSeconds, type RttSignalInfo, type TimelineState } from "./state";
import {
  formatRateHz,
  type RateReply,
  setConnectionStatus,
  showRate,
  stopFollowing,
  syncFollowButton,
  syncRecordButton,
  updateEventsUi,
} from "./toolbar";

interface StatsReply {
  hss: { records: number; lost: number; skipped?: number; bytes?: number };
  poll?: { cycles: number; errors: number };
}

export interface StatusSyncDeps {
  readonly client: Client;
  readonly state: TimelineState;
  getPendingOpenTarget(): string | null;
  consumePendingOpenTarget(): string | null;
  syncSourceDropdown(): void;
  refreshRecordingsList(): Promise<void>;
  showSessionBanner(opts: SessionBannerOpts): void;
  openRecordingSource(target: string): Promise<void>;
  loadSeries(): Promise<void>;
  requestRefresh(): void;
  resetStreamRenderEnd(): void;
  wakeScheduler(): void;
  openExportPopover(): void;
  refreshPresetsFromServer(): Promise<void> | undefined;
  renderRttSignals(): void;
  onStatusSynced?(deviceLabel?: string): void;
}

export interface StatusSyncController {
  applyEvent(event: TimelineEvent): void;
  refreshStatus(): Promise<void>;
  startSession(): Promise<void>;
  wireClientEvents(): void;
}

export function createStatusSync(deps: StatusSyncDeps): StatusSyncController {
  const { client, state } = deps;
  let lastMaxRateHz: number | null = null;

  function applyEvent(event: TimelineEvent): void {
    const seconds = event.t / NS;
    if (seconds > 0 && (state.historyStart === 0 || seconds < state.historyStart)) {
      state.historyStart = Math.max(0, seconds);
    }
    state.allEvents.push({ ...event, t: seconds });
    if (state.allEvents.length > 200) {
      state.allEvents.shift();
    }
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
      if (state.followLive) {
        deps.wakeScheduler();
      }
    } else if (
      event.kind === EVENT_RESET ||
      event.kind === EVENT_RELOAD ||
      event.kind === EVENT_FAULT ||
      event.kind === EVENT_DISCONNECTED
    ) {
      state.markers.push({ t: seconds, kind: event.kind, detail: event.detail });
      if (event.kind === EVENT_DISCONNECTED && shouldStopFollowOnDisconnect(state)) {
        stopFollowing(state);
      }
    }
    updateEventsUi(state, (ev) => {
      stopFollowing(state);
      state.viewEnd = ev.t + spanSeconds(state.division) * 0.5;
      deps.requestRefresh();
    });
  }

  async function refreshStatus(): Promise<void> {
    if (document.hidden) return;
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
        try {
          showRate(await client.call<RateReply>("timeline.rate"), state);
        } catch {
          // Non-fatal: rate selector updates on next status tick.
        }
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
      {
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
          syncRecordButton(state, !!runId);
          const pin = document.getElementById("preview-pin");
          if (pin) pin.hidden = !runId;
        }
      }
      const prevConnected = state.lastConnectedTarget;
      state.lastConnectedTarget = status.connected;
      if (status.connected) {
        setConnectionStatus(`${status.device} @ ${(status.speedKhz ?? 0) / 1000} MHz`, "connected");
        deps.onStatusSynced?.(status.device ?? "");
        if (!prevConnected && !state.offlineView) {
          state.followLive = true;
          state.clockPll.reset();
          syncFollowButton(state);
          if (!state.previewRunId && !state.previewBusy) {
            const queued = draftSignals(state);
            if (state.planDraft?.some(isDraftSeries) && queued.length > 0) {
              try {
                await editDraft(client, state, queued, state.sampleRateHz || 1000);
              } catch {
                // Leave offline draft visible until symbols/target match.
              }
            }
            await deps.loadSeries();
            if (state.series.length === 0) {
              await deps.refreshPresetsFromServer();
            }
          }
          deps.wakeScheduler();
        }
      } else {
        if (!state.offlineView && shouldStopFollowOnDisconnect(state) && state.series.length > 0) {
          stopFollowing(state);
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
        setConnectionStatus(t("tl.status.disconnected"), "disconnected");
        deps.onStatusSynced?.("");
      }
      {
        const pending = state.pendingControl;
        const snapshot = await client.call<BrokerStatus>("broker.status");
        const warning = phaseWarning(snapshot);
        if (warning) setConnectionStatus(warning, "disconnected");
        if (pending && state.pendingControl === pending) {
          const result = controlResult(snapshot, pending);
          const measure = document.getElementById("measure");
          if (measure) measure.textContent = t(`tl.preview.${result}`, { id: pending.approvalId });
          if (result !== "pending") state.pendingControl = undefined;
        }
      }
      syncFollowButton(state);

      let lostCount = 0;
      let skippedCount = 0;
      try {
        const stats = await client.call<StatsReply>("session.stats");
        lostCount = stats.hss.lost;
        skippedCount = stats.hss.skipped ?? 0;
      } catch {
        // Non-fatal: keep rate summary visible even if stats are unavailable
      }

      const hwSeries = state.series.filter(
        (item) => item.actualMode === "hss" || item.actualMode === "probe-timed",
      );
      const pollCount = state.series.filter((item) => item.actualMode === "poll").length;
      const rttCount = state.series.filter((item) => item.actualMode === "rtt").length;
      const parts: string[] = [];
      if (hwSeries.length > 0) {
        const hwLabel = hwSeries.some((item) => item.actualMode === "probe-timed") ? "HW" : "HSS";
        const rate = hwSeries[0]?.rateHz ?? 0;
        const rateText = rate > 0 ? formatRateHz(Math.round(rate)) : "0 Hz";
        const diag =
          skippedCount > 0 ? `skip ${skippedCount}, drop ${lostCount}` : `drop ${lostCount}`;
        parts.push(`${hwLabel} ${hwSeries.length} @ ${rateText} (${diag})`);
      }
      if (pollCount > 0) {
        const pRate = state.series.find((item) => item.actualMode === "poll")?.rateHz ?? 0;
        parts.push(`Poll ${pollCount} @ ${formatRateHz(Math.round(pRate))}`);
      }
      if (rttCount > 0) {
        parts.push(`RTT ${rttCount}`);
      }
      const ratesEl = document.getElementById("rates");
      if (ratesEl) {
        ratesEl.textContent = parts.join(" │ ");
        ratesEl.title =
          skippedCount > 0 ? t("tl.status.skipTip") : lostCount > 0 ? t("tl.status.dropTip") : "";
      }
    } catch {
      setConnectionStatus(t("tl.status.reconnecting"), "reconnecting");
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
    showRate(await client.call<RateReply>("timeline.rate"), state);
    await deps.refreshPresetsFromServer();
    await deps.refreshRecordingsList();
    await deps.loadSeries();
    if (deps.getPendingOpenTarget()) {
      const target = deps.consumePendingOpenTarget();
      if (target) {
        await deps.openRecordingSource(target);
      }
    }
  }

  function wireClientEvents(): void {
    client.onSamples = (batches) => {
      if (state.offlineView) return;
      state.streamBuffer.appendBatches(batches);
      if (state.followLive) {
        deps.wakeScheduler();
      }
    };
    client.onEvent = (event) => {
      if (state.offlineView) return;
      applyEvent(event);
      if (event.kind === EVENT_RELOAD) {
        state.followLive = true;
        state.clockPll.reset();
        syncFollowButton(state);
      }
      if (
        event.kind !== EVENT_HALTED &&
        event.kind !== EVENT_RESUMED &&
        event.kind !== EVENT_DISCONNECTED
      ) {
        void deps.loadSeries();
      }
    };
    client.onIdentityError = (message) => {
      setConnectionStatus(message, "disconnected");
    };
    client.onConnection = (connected) => {
      if (!connected) {
        state.pendingControl = undefined;
        state.previewRunId = undefined;
      }
      if (connected) {
        void startSession();
      } else {
        setConnectionStatus(t("tl.status.reconnecting"), "reconnecting");
      }
    };
    client.onDisconnected = (note) => {
      if (state.offlineView) return;
      if (shouldStopFollowOnDisconnect(state)) stopFollowing(state);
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

  return {
    applyEvent,
    refreshStatus,
    startSession,
    wireClientEvents,
  };
}

export function pollRttSignals(client: Client, state: TimelineState, onUpdated: () => void): void {
  if (client && !document.hidden) {
    void client
      .call<{ signals: RttSignalInfo[] }>("rtt.signals")
      .then((res) => {
        state.rttSignals = res.signals ?? [];
        onUpdated();
      })
      .catch(() => undefined);
  }
}
