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
import type { PreviewRunStatus } from "../previewCapture";
import type { PlaybackMetaDto, PreviewStatus, RollingStatusDto } from "../protocol";
import { spanSeconds } from "./math";
import { controlResult, phaseWarning } from "./previewControl";
import { draftSignals, editDraft } from "./previewDraft";
import type { SessionBannerOpts } from "./recordingUi";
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

interface RecordingInfoReply {
  active: boolean;
  path: string;
  startedNs: number;
  samples: number;
  dropped: number;
}

export interface StatusSyncDeps {
  readonly client: Client;
  readonly state: TimelineState;
  getPendingOpenTarget(): string | null;
  consumePendingOpenTarget(): string | null;
  updateRollingUi(rolling: RollingStatusDto | null): void;
  syncSourceDropdown(): void;
  refreshRecordingsList(): Promise<void>;
  showSessionBanner(opts: SessionBannerOpts): void;
  saveRollingArchive(): Promise<void>;
  openRecordingSource(target: string): Promise<void>;
  loadSeries(): Promise<void>;
  requestRefresh(): void;
  resetStreamRenderEnd(): void;
  wakeScheduler(): void;
  openExportPopover(): void;
  showRecordingBanner(): void;
  refreshPresetsFromServer(): Promise<void> | undefined;
  renderRttSignals(): void;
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
      if (event.kind === EVENT_DISCONNECTED && !state.playbackMeta) {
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
        recording?: string | null;
        recordingInfo?: RecordingInfoReply | null;
        lastRecordingPath?: string | null;
        rolling?: RollingStatusDto | null;
        currentSource?: "live" | "playback";
        playback?: PlaybackMetaDto | null;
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
      deps.updateRollingUi(status.rolling ?? null);
      if (status.currentSource === "playback" && status.playback) {
        if (state.playbackMeta?.id !== status.playback.id) {
          state.playbackMeta = status.playback;
          deps.syncSourceDropdown();
        }
      } else if (state.playbackMeta) {
        state.playbackMeta = null;
        deps.syncSourceDropdown();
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
      if (client.channel === "preview") {
        const run = await client.call<PreviewRunStatus>("preview.run.status");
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
      } else if (recSeqBefore === state.recordActionSeq) {
        if (status.recordingInfo?.active) {
          state.recordingStartedAt = status.recordingInfo.startedNs / NS;
          state.recordingSamples = status.recordingInfo.samples;
          state.recordingDropped = status.recordingInfo.dropped;
          syncRecordButton(state, true);
        } else if (typeof status.recording === "string") {
          syncRecordButton(state, true);
        } else if (state.recording) {
          // Stopped externally (e.g. VS Code command palette).
          const endedAt = nowSeconds(state);
          const path = status.lastRecordingPath ?? "";
          if (path) {
            state.lastRecording = {
              path,
              startedAt: state.recordingStartedAt,
              endedAt,
              samples: state.recordingSamples,
              dropped: state.recordingDropped,
            };
            deps.showRecordingBanner();
          }
          state.recordingStartedAt = null;
          syncRecordButton(state, false);
          stopFollowing(state);
        } else {
          syncRecordButton(state, false);
          if (status.lastRecordingPath && !state.lastRecording) {
            state.lastRecording = {
              path: status.lastRecordingPath,
              startedAt: null,
              endedAt: null,
              samples: 0,
              dropped: 0,
            };
          }
        }
      }
      const prevConnected = state.lastConnectedTarget;
      state.lastConnectedTarget = status.connected;
      if (status.connected) {
        if (state.playbackMeta) {
          setConnectionStatus(
            t("tl.status.playback", { label: state.playbackMeta.label }),
            "connected",
          );
        } else {
          setConnectionStatus(
            `${status.device} @ ${(status.speedKhz ?? 0) / 1000} MHz`,
            "connected",
          );
          if (!prevConnected) {
            state.followLive = true;
            state.clockPll.reset();
            syncFollowButton(state);
            if (client.channel === "preview" && !state.previewRunId && !state.previewBusy) {
              const queued = draftSignals(state);
              if (state.previewDraft?.some((s) => s.seriesId < 0) && queued.length > 0) {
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
        }
      } else if (state.playbackMeta) {
        setConnectionStatus(
          t("tl.status.offlinePlayback", { label: state.playbackMeta.label }),
          "disconnected",
        );
      } else {
        if (prevConnected && state.series.length > 0 && state.followLive) {
          stopFollowing(state);
          const segText = state.rollingStatus
            ? t("tl.banner.sessionStoppedSeg", {
                segs: state.rollingStatus.segments,
                span: state.rollingStatus.spanSecs.toFixed(1),
              })
            : "";
          deps.showSessionBanner({
            variant: "warn",
            badge: t("tl.banner.disconnectedBadge"),
            text: t("tl.banner.sessionStopped", { seg: segText }),
            primaryLabel:
              state.rollingStatus && state.rollingStatus.samples > 0
                ? t("tl.saveRolling.label")
                : undefined,
            onPrimary: () => {
              void deps.saveRollingArchive();
            },
            secondaryLabel: t("tl.recBanner.csv"),
            onSecondary: () => deps.openExportPopover(),
          });
        } else if (state.series.length > 0 && state.followLive) {
          stopFollowing(state);
        }
        setConnectionStatus(t("tl.status.disconnected"), "disconnected");
      }
      if (client.channel === "preview") {
        const pending = state.pendingControl;
        const snapshot = await client.call<PreviewStatus>("preview.status");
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
      if (
        target &&
        (client.channel === "preview" || !state.lastConnectedTarget || state.series.length === 0)
      ) {
        await deps.openRecordingSource(target);
      }
    }
  }

  function wireClientEvents(): void {
    client.onSamples = (batches) => {
      state.streamBuffer.appendBatches(batches);
      if (state.followLive) {
        deps.wakeScheduler();
      }
    };
    client.onEvent = (event) => {
      applyEvent(event);
      if (event.kind === EVENT_RELOAD && !state.playbackMeta) {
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
      stopFollowing(state);
      deps.updateRollingUi(note.rolling ?? state.rollingStatus);
      const r = note.rolling;
      const savedSummary = r
        ? t("tl.banner.probeSavedRolling", {
            segs: r.segments,
            span: r.spanSecs.toFixed(1),
            pts: r.samples,
          })
        : note.savedPath
          ? t("tl.banner.probeSavedPath", { path: note.savedPath })
          : t("tl.banner.probeInMemory");
      deps.showSessionBanner({
        variant: "warn",
        badge: t("tl.banner.probeDisconnectedBadge"),
        text: t("tl.banner.probeText", { reason: note.reason, summary: savedSummary }),
        primaryLabel: r && r.samples > 0 ? t("tl.saveRolling.label") : undefined,
        onPrimary: () => {
          void deps.saveRollingArchive();
        },
        secondaryLabel: t("tl.recBanner.csv"),
        onSecondary: () => deps.openExportPopover(),
      });
      void deps.refreshRecordingsList();
    };
    client.onRecordState = (rec) => {
      if (client.channel === "preview") return;
      state.recordActionSeq++;
      if (rec.active) {
        state.recordingStartedAt =
          typeof rec.startedNs === "number" ? rec.startedNs / NS : nowSeconds(state);
        state.recordingSamples = rec.samples;
        state.recordingDropped = rec.dropped;
        syncRecordButton(state, true);
      } else {
        const wasRecording = state.recording;
        const endedAt = nowSeconds(state);
        const path = rec.lastRecordingPath ?? rec.path ?? "";
        if (path && (wasRecording || rec.samples > 0)) {
          state.lastRecording = {
            path,
            startedAt:
              typeof rec.startedNs === "number" ? rec.startedNs / NS : state.recordingStartedAt,
            endedAt,
            samples: rec.samples,
            dropped: rec.dropped,
          };
          deps.showRecordingBanner();
        }
        state.recordingStartedAt = null;
        syncRecordButton(state, false);
        if (wasRecording) {
          stopFollowing(state);
        }
      }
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
