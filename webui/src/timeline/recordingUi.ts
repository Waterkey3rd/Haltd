import type { Client, SeriesInfo, TimelineEvent } from "../client";
import { t } from "../i18n";
import type { RunEntry } from "../protocol";
import type { OperatorResult } from "./analysis/model";
import { byId, el } from "./dom";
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

function setBannerBtn(id: string, label?: string, onClick?: () => void): void {
  const btn = byId<HTMLButtonElement>(id);
  if (!btn) return;
  btn.hidden = !(label && onClick);
  btn.textContent = label ?? "";
  btn.onclick = onClick ?? null;
}

export function createRecordingUi(deps: RecordingUiDeps): RecordingUiController {
  const { client, state } = deps;
  let runs: RunEntry[] = [];

  const openAnalysis = (dir?: string) =>
    void import("./analysis/Panel").then(({ showAnalysis }) =>
      showAnalysis(
        client,
        runs,
        dir ?? state.offlineView?.dir ?? runs[0]?.dir,
        deps.onMountDerived,
      ),
    );
  byId("preview-analysis")?.addEventListener("click", () => openAnalysis());
  byId("preview-tools")?.addEventListener(
    "click",
    () => void import("./tools/Panel").then(({ showControlledTool }) => showControlledTool(client)),
  );
  byId("preview-bundle")?.addEventListener(
    "click",
    () =>
      void import("./bundle/Panel").then(({ showBundleCompat }) =>
        showBundleCompat(client, runs, state.offlineView?.dir ?? runs[0]?.dir),
      ),
  );

  const wsRpcParam = (): Record<string, string> =>
    state.workspace ? { workspace: state.workspace } : {};

  function syncSourceDropdown(): void {
    const select = byId<HTMLSelectElement>("recording-source");
    if (!select) return;
    const liveGroup = el("optgroup", { label: t("tl.source.groupLive") });
    liveGroup.append(new Option(t("tl.source.live"), "live"));
    const children: HTMLElement[] = [liveGroup];
    if (runs.length > 0) {
      const pbGroup = el("optgroup", { label: t("tl.source.groupPlayback") });
      for (const run of runs) {
        const date = run.modifiedUnixMs ? new Date(run.modifiedUnixMs).toLocaleString() : "";
        const opt = new Option(`${date} · ${run.runId.slice(-8)}`, run.dir);
        opt.title = run.dir;
        pbGroup.append(opt);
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
    } catch {
      // Ignore when backend is not connected yet
    }
  }

  function showSessionBanner(opts: SessionBannerOpts): void {
    const banner = byId("session-banner");
    const badge = byId("session-banner-badge");
    const text = byId("session-banner-text");
    if (!banner || !badge || !text) return;
    banner.classList.remove("is-warn", "is-playback");
    banner.classList.add(opts.variant === "warn" ? "is-warn" : "is-playback");
    badge.textContent = opts.badge;
    text.textContent = opts.text;
    setBannerBtn("session-banner-primary", opts.primaryLabel, opts.onPrimary);
    setBannerBtn("session-banner-secondary", opts.secondaryLabel, opts.onSecondary);
    banner.hidden = false;
  }

  const hideSessionBanner = () => {
    const banner = byId("session-banner");
    if (banner) banner.hidden = true;
  };

  async function closeActiveOfflineView(): Promise<void> {
    const prev = state.offlineView;
    state.offlineView = undefined;
    if (prev) await client.call("view.close", { viewId: prev.viewId }).catch(() => {});
  }

  function resetTransientView(): void {
    state.lastColumns = null;
    state.cursorRangeStatsKey = "";
    state.cursorRangeStats.clear();
    state.lastRevision = 0;
    state.halts = [];
    state.markers = [];
    state.allEvents = [];
    deps.resetStreamRenderEnd();
  }

  async function loadEvents(params: Record<string, unknown>): Promise<void> {
    const reply = await client
      .call<{ events: TimelineEvent[] }>("events.query", params)
      .catch(() => null);
    reply?.events.forEach(deps.applyEvent);
  }

  async function openRecordingSource(target: string): Promise<void> {
    try {
      if (target === "live") {
        await closeActiveOfflineView();
        hideSessionBanner();
        resetTransientView();
        await loadEvents({});
        await deps.loadSeries();
        deps.setMeasureText(t("tl.rec.returnedLive"));
        return;
      }

      const opened = await client.call<OpenedOfflineView>("view.open", { dir: target });
      await closeActiveOfflineView();
      const s = opened.summary;
      state.offlineView = {
        viewId: opened.viewId,
        runId: s.runId,
        dir: target,
        totalSamples: s.totalSamples,
        completenessStatus: s.completeness.status,
        originNs: s.actualBoundsNs ? s.actualBoundsNs[0] : s.createdHostNs,
        durationSec: s.actualBoundsNs
          ? Math.max(0.01, (s.actualBoundsNs[1] - s.actualBoundsNs[0]) / NS)
          : 1,
        rttChannels: (s.rttChannels ?? []).map(({ channel, name }) => ({ channel, name })),
      };
      stopFollowing(state);
      resetTransientView();
      state.historyStart = 0;
      state.cursorA = null;
      state.cursorB = null;
      state.sampleCursor = null;
      state.sampleCursorPinned = false;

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
      await loadEvents({ viewId: opened.viewId });
      deps.rebuild();
      deps.fitAllHistory();
      showSessionBanner({
        variant: "playback",
        badge: t("tl.rec.playbackBadge"),
        text: `${t("tl.rec.loadedPlayback", { label: s.runId, samples: s.totalSamples })} · ${s.completeness.status}`,
        primaryLabel: t("tl.preview.analysis"),
        onPrimary: () => openAnalysis(target),
        secondaryLabel: t("tl.rec.backToLive"),
        onSecondary: () => void openRecordingSource("live"),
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
