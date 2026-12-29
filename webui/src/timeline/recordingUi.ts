import type { Client, SeriesInfo, TimelineEvent } from "../client";
import { t } from "../i18n";
import type { OperatorResult } from "./analysis/model";
import type { RunEntry } from "./runHistory";
import { NS, setSeriesList, type TimelineState } from "./state";
import { stopFollowing } from "./toolbar";

interface OpenedOfflineView {
  viewId: number;
  runId: string;
  summary: {
    runId: string;
    completeness: { status: string };
    createdHostNs: number;
    actualBoundsNs: [number, number] | null;
    totalSamples: number;
    sources: { id: number; name: string; unit?: string | null; samples: number }[];
    rttChannels?: { channel: number; name: string }[];
  };
}

export interface SessionBannerOpts {
  variant: "warn" | "playback";
  badge: string;
  text: string;
  primaryLabel?: string;
  onPrimary?: () => void;
  secondaryLabel?: string;
  onSecondary?: () => void;
}

export interface RecordingUiDeps {
  readonly client: Client;
  readonly state: TimelineState;
  applyEvent(event: TimelineEvent): void;
  loadSeries(): Promise<void>;
  rebuild(): void;
  fitAllHistory(): void;
  resetStreamRenderEnd(): void;
  setMeasureText(text: string): void;
  openExportPopover(): void;
  onMountDerived?(result: OperatorResult): void;
  onRunsUpdated?(runs: readonly RunEntry[]): void;
  onModeChanged?(): void;
}

export interface RecordingUiController {
  wsRpcParam(): Record<string, string>;
  getRuns(): readonly RunEntry[];
  syncSourceDropdown(): void;
  refreshRecordingsList(): Promise<void>;
  showSessionBanner(opts: SessionBannerOpts): void;
  hideSessionBanner(): void;
  openRecordingSource(target: string): Promise<void>;
}

export function formatDurationClock(secs: number): string {
  const total = Math.max(0, Math.round(secs));
  const mm = String(Math.floor(total / 60)).padStart(2, "0");
  const ss = String(total % 60).padStart(2, "0");
  return `${mm}:${ss}`;
}

export function createRecordingUi(deps: RecordingUiDeps): RecordingUiController {
  const { client, state } = deps;
  let runs: RunEntry[] = [];
  const analysis = document.getElementById("preview-analysis");
  analysis?.addEventListener("click", async () => {
    const { showAnalysis } = await import("./analysis/Panel");
    showAnalysis(client, runs, state.offlineView?.dir ?? runs[0]?.dir, deps.onMountDerived);
  });
  const toolsBtn = document.getElementById("preview-tools");
  toolsBtn?.addEventListener("click", async () => {
    const { showControlledTool } = await import("./tools/Panel");
    showControlledTool(client);
  });
  const bundleBtn = document.getElementById("preview-bundle");
  bundleBtn?.addEventListener("click", async () => {
    const { showBundleCompat } = await import("./bundle/Panel");
    showBundleCompat(client, runs, state.offlineView?.dir ?? runs[0]?.dir);
  });

  function wsRpcParam(): Record<string, string> {
    return state.workspace ? { workspace: state.workspace } : {};
  }

  function syncSourceDropdown(): void {
    const select = document.getElementById("recording-source") as HTMLSelectElement | null;
    if (analysis) analysis.hidden = false;
    if (bundleBtn) bundleBtn.hidden = false;
    if (toolsBtn) toolsBtn.hidden = false;
    if (!select) return;
    const liveGroup = document.createElement("optgroup");
    liveGroup.label = t("tl.source.groupLive");
    liveGroup.append(new Option(t("tl.source.live"), "live"));

    const children: HTMLElement[] = [liveGroup];
    if (runs.length > 0) {
      const pbGroup = document.createElement("optgroup");
      pbGroup.label = t("tl.source.groupPlayback");
      for (const run of runs) {
        const date = run.modifiedUnixMs ? new Date(run.modifiedUnixMs).toLocaleString() : "";
        const option = new Option(`${date} · ${run.runId.slice(-8)}`, run.dir);
        option.title = run.dir;
        pbGroup.append(option);
      }
      children.push(pbGroup);
    }
    select.replaceChildren(...children);
    select.value = state.offlineView?.dir ?? "live";
  }

  async function refreshRecordingsList(): Promise<void> {
    try {
      runs = (await client.call<{ runs: RunEntry[] }>("run.list", wsRpcParam())).runs;
      syncSourceDropdown();
      deps.onRunsUpdated?.(runs);
      return;
    } catch {
      // Ignore when backend is not connected yet
    }
  }

  function showSessionBanner(opts: SessionBannerOpts): void {
    const banner = document.getElementById("session-banner");
    const badge = document.getElementById("session-banner-badge");
    const text = document.getElementById("session-banner-text");
    const pri = document.getElementById("session-banner-primary") as HTMLButtonElement | null;
    const sec = document.getElementById("session-banner-secondary") as HTMLButtonElement | null;
    if (!banner || !badge || !text) return;
    banner.classList.remove("is-warn", "is-playback");
    banner.classList.add(opts.variant === "warn" ? "is-warn" : "is-playback");
    badge.textContent = opts.badge;
    text.textContent = opts.text;
    if (pri) {
      if (opts.primaryLabel && opts.onPrimary) {
        pri.textContent = opts.primaryLabel;
        pri.hidden = false;
        pri.onclick = opts.onPrimary;
      } else {
        pri.hidden = true;
        pri.onclick = null;
      }
    }
    if (sec) {
      if (opts.secondaryLabel && opts.onSecondary) {
        sec.textContent = opts.secondaryLabel;
        sec.hidden = false;
        sec.onclick = opts.onSecondary;
      } else {
        sec.hidden = true;
        sec.onclick = null;
      }
    }
    banner.hidden = false;
  }

  function hideSessionBanner(): void {
    const banner = document.getElementById("session-banner");
    if (banner) banner.hidden = true;
  }

  async function closeActiveOfflineView(): Promise<void> {
    const prev = state.offlineView;
    state.offlineView = undefined;
    if (!prev) return;
    try {
      await client.call("view.close", { viewId: prev.viewId });
    } catch {
      // Ignore if daemon restarted or view was already dropped.
    }
  }

  async function openRecordingSource(target: string): Promise<void> {
    try {
      if (target === "live") {
        await closeActiveOfflineView();
        hideSessionBanner();
        state.lastColumns = null;
        state.cursorRangeStatsKey = "";
        state.cursorRangeStats.clear();
        state.lastRevision = 0;
        state.halts = [];
        state.markers = [];
        state.allEvents = [];
        deps.resetStreamRenderEnd();
        try {
          const evReply = await client.call<{ events: TimelineEvent[] }>("events.query", {});
          evReply.events.forEach(deps.applyEvent);
        } catch {
          // Optional on reconnect
        }
        await deps.loadSeries();
        deps.setMeasureText(t("tl.rec.returnedLive"));
        return;
      }

      const opened = await client.call<OpenedOfflineView>("view.open", { dir: target });
      await closeActiveOfflineView();
      const s = opened.summary;
      const originNs = s.actualBoundsNs ? s.actualBoundsNs[0] : s.createdHostNs;
      const durationSec = s.actualBoundsNs
        ? Math.max(0.01, (s.actualBoundsNs[1] - s.actualBoundsNs[0]) / NS)
        : 1;
      const rttChannels = (s.rttChannels ?? []).map((c) => ({ channel: c.channel, name: c.name }));
      state.offlineView = {
        viewId: opened.viewId,
        runId: s.runId,
        dir: target,
        totalSamples: s.totalSamples,
        completenessStatus: s.completeness.status,
        originNs,
        durationSec,
        rttChannels,
      };
      stopFollowing(state);
      state.lastColumns = null;
      state.cursorRangeStatsKey = "";
      state.cursorRangeStats.clear();
      state.lastRevision = 0;
      state.historyStart = 0;
      state.halts = [];
      state.markers = [];
      state.allEvents = [];
      state.cursorA = null;
      state.cursorB = null;
      state.sampleCursor = null;
      state.sampleCursorPinned = false;
      deps.resetStreamRenderEnd();

      const offlineSeries: SeriesInfo[] = s.sources.map((src) => ({
        seriesId: src.id,
        name: src.name,
        root: src.name,
        actualMode: "playback",
        rateHz: 0,
        error: null,
        group: src.name,
        color: null,
      }));
      setSeriesList(state, offlineSeries);
      try {
        const evReply = await client.call<{ events: TimelineEvent[] }>("events.query", {
          viewId: opened.viewId,
        });
        evReply.events.forEach(deps.applyEvent);
      } catch {
        // Optional boundaries
      }
      deps.rebuild();
      deps.fitAllHistory();
      showSessionBanner({
        variant: "playback",
        badge: t("tl.rec.playbackBadge"),
        text: `${t("tl.rec.loadedPlayback", { label: s.runId, samples: s.totalSamples })} · ${s.completeness.status}`,
        primaryLabel: t("tl.preview.analysis"),
        onPrimary: () => {
          void import("./analysis/Panel").then(({ showAnalysis }) =>
            showAnalysis(client, runs, target, deps.onMountDerived),
          );
        },
        secondaryLabel: t("tl.rec.backToLive"),
        onSecondary: () => {
          void openRecordingSource("live");
        },
      });
    } catch (error) {
      deps.setMeasureText(String(error));
    } finally {
      syncSourceDropdown();
      deps.onModeChanged?.();
    }
  }

  return {
    wsRpcParam,
    getRuns: () => runs,
    syncSourceDropdown,
    refreshRecordingsList,
    showSessionBanner,
    hideSessionBanner,
    openRecordingSource,
  };
}
