import "../style.css";
import { Client } from "../client";
import { notifyHostBridgeReady } from "../core/hostBridge";
import { onLocaleChange, syncNavLinks, t, toggleLocale, wireLangToggles } from "../i18n";
import { openPluginsManagerModal } from "../shared/pluginsManager";
import { ThemeManager } from "../theme";
import { initWorkbenchController, type WorkbenchController } from "../workbench/controller";
import {
  isMinimalChrome,
  resolveInitialSurface,
  workbenchLocaleSignal,
} from "../workbench/surface";
import type { OperatorResult } from "./analysis/model";
import { createCommandPalette } from "./commandPalette";
import { bindCursorStatsClient } from "./cursorInspector";
import { attachSharedAxisInteractions } from "./cursors";
import {
  type DerivedDrawerCallbacks,
  type PluginUiEntry,
  renderDerivedDrawer,
  syncDerivedCursor,
  syncDerivedViewport,
  updateDerivedBadge,
} from "./derivedDrawer";
import {
  buildLiveDerivedOverlay,
  type LiveOverlayPayload,
  mountOfflineDerivedOnTimeline,
} from "./derivedView";
import { byId } from "./dom";
import { createDrawerController } from "./drawerController";
import { ExportUiController } from "./exportCsv";
import { BUILTIN_FFT_PLUGIN_ID, type FftDockController, mountFftDockPane } from "./FftDockPane";
import { renderRttSignalsDrawer } from "./legend";
import { spanSeconds } from "./math";
import { attachOverviewScrubber } from "./overview";
import { addSignalExpr, pinCursors } from "./planDraft";
import { PluginDrawerHost, type PluginUiSlot } from "./pluginHost";
import { PresetController } from "./presets";
import { createQueryController } from "./queryController";
import { createRecordingUi } from "./recordingUi";
import { mountSelectionCapsule, type SelectionCapsuleController } from "./SelectionCapsule";
import { createSeriesActions } from "./seriesActions";
import { wireKeyboardShortcuts } from "./shortcuts";
import { addPin, createInitialState, saveExprHistory } from "./state";
import { createStatusSync, pollRttSignals } from "./statusSync";
import {
  renderHelpModal,
  showRate,
  stopFollowing,
  syncDivisionControls,
  syncFollowButton,
  syncRecordButton,
  updateEventsUi,
  updateSuggestions,
  wireToolbar,
} from "./toolbar";
import { createTopChrome } from "./topChrome";
import {
  applySeriesFilter,
  bindTrackLayoutObserver,
  rebuildTracks,
  syncTracksAppearance,
} from "./tracks";

const STATUS_MS = 1000;
const themeManager = new ThemeManager();
wireLangToggles();
const state = createInitialState(themeManager.getCanvasTheme());
const client = new Client();

bindCursorStatsClient(client, {
  onPin: () => void pinCursors(client, state),
  onZoom: () => {
    if (state.cursorA !== null && state.cursorB !== null) {
      seriesActions.zoomToRange(state.cursorA, state.cursorB);
    }
  },
  onClear: () => seriesActions.clearCursors(),
});

let exportUi: ExportUiController | null = null;
let presetController: PresetController | null = null;
let pendingOpenTarget: string | null = null;
let lastLiveOverlayRev = -1;
let lastExternalSeriesRev = -1;
let pollingOverlays = false;
let lastTableViewportUpdate = 0;
let pluginUiPanels: PluginUiEntry[] = [];
let workbenchCtrl: WorkbenchController | null = null;

{
  const qs = new URLSearchParams(window.location.search);
  state.workspace = qs.get("workspace")?.trim() || null;
  pendingOpenTarget = qs.get("open")?.trim() || null;
}

const setMeasureText = (text: string) => {
  const m = byId("measure");
  if (m) m.textContent = text;
};

const notifyDocks = (ev: "view" | "live" | "cursors" | "series" | "theme") => {
  pluginDrawerHost?.notifyContext(ev);
  fftDock?.notify(ev);
};

const queryCtrl = createQueryController({
  client,
  state,
  onRebuild: () => rebuild(),
  getLegendCallbacks: () => seriesActions.legendCallbacks,
  onLayoutChanged: () => {
    notifyDocks("view");
    selectionCapsule?.sync();
  },
  onLiveTick: () => {
    notifyDocks("live");
    const now = performance.now();
    if (now - lastTableViewportUpdate >= 150) {
      lastTableViewportUpdate = now;
      syncDerivedViewport(state);
    }
  },
  onViewChanged: () => {
    notifyDocks("view");
    syncDerivedViewport(state);
    selectionCapsule?.sync();
  },
  onCursorsChanged: () => {
    notifyDocks("cursors");
    syncDerivedCursor(state);
    selectionCapsule?.sync();
  },
});

const derivedDrawerCallbacks: DerivedDrawerCallbacks = {
  jumpToTime: (tSec) => {
    stopFollowing(state);
    state.sampleCursor = tSec;
    state.sampleCursorPinned = true;
    state.viewEnd = tSec + spanSeconds(state.division) * 0.5;
    syncFollowButton(state);
    queryCtrl.requestRefresh();
    queryCtrl.scheduler.invalidate("inspector", "overlays");
  },
  focusSpan: (start, end) => seriesActions.interactionCallbacks.onFocusSpan(start, end),
  onCleared: () => {
    rebuild();
    syncDerivedDrawer();
    queryCtrl.requestRefresh();
  },
};

const drawerCtrl = createDrawerController({
  onNativeOpened: (tab) => {
    fftDock?.setVisible(tab === "fft");
    if (tab === "cursors") queryCtrl.scheduler.invalidate("inspector");
    else if (tab === "derived") syncDerivedDrawer();
    else if (tab === "rtt") renderRttSignalsDrawer(state, seriesActions.legendCallbacks);
  },
  onPluginActiveChanged: (pluginId) => {
    if (pluginId !== null || drawerCtrl.activeNative() !== "fft") fftDock?.setVisible(false);
    pluginDrawerHost?.setActivePlugin(pluginId);
  },
  onLayoutChanged: () => queryCtrl.scheduler.invalidate("layout"),
});

const fftDock: FftDockController | null = mountFftDockPane(byId("drawer-fft"), client, state);
const pluginDrawerHost = new PluginDrawerHost(
  client,
  state,
  derivedDrawerCallbacks,
  (pluginId) => drawerCtrl.togglePlugin(pluginId),
  () => drawerCtrl.close(),
);

function syncDerivedDrawer(): void {
  renderDerivedDrawer(state, derivedDrawerCallbacks, client, pluginUiPanels);
}

function mountDerivedResult(result: OperatorResult): void {
  const bounds = mountOfflineDerivedOnTimeline(state, result);
  stopFollowing(state);
  if (bounds.maxSec > bounds.minSec) seriesActions.zoomToRange(bounds.minSec, bounds.maxSec);
  else state.viewEnd = bounds.maxSec + spanSeconds(state.division) * 0.5;
  rebuild();
  syncDerivedDrawer();
  drawerCtrl.openNative("derived");
  queryCtrl.requestRefresh();
}

async function pollLiveDerivedOverlays(): Promise<void> {
  if (client.channel !== "v2" || pollingOverlays) return;
  pollingOverlays = true;
  try {
    const res = await client.call<{
      revision: number;
      seriesRevision: number;
      originNs: number;
      overlays: LiveOverlayPayload[];
    }>("source.derivedOverlays");
    if (res.seriesRevision !== lastExternalSeriesRev) {
      await queryCtrl.loadSeries();
      lastExternalSeriesRev = res.seriesRevision;
    }
    if (state.derivedOverlay?.source === "offline") {
      lastLiveOverlayRev = -1;
      return;
    }
    if (res.revision !== lastLiveOverlayRev) {
      lastLiveOverlayRev = res.revision;
      const prevTentative =
        state.derivedOverlay?.source === "live" ? state.derivedOverlay.tentative : null;
      const merged = buildLiveDerivedOverlay(res.overlays ?? [], res.originNs ?? 0);
      if (merged || state.derivedOverlay?.source === "live") {
        state.derivedOverlay = merged;
        if (prevTentative !== (merged?.tentative ?? null)) rebuild();
        syncDerivedDrawer();
        queryCtrl.scheduler.invalidate("overlays");
      }
    }
  } catch {
    // Live derived overlays optional
  } finally {
    pollingOverlays = false;
  }
}

async function pollPluginUiPanels(): Promise<void> {
  if (client.channel !== "v2") return;
  try {
    const res = await client.call<{
      plugins: {
        id: string;
        uiTitle?: string | null;
        uiUrl?: string | null;
        uiSlot?: PluginUiSlot | null;
        uiAllowedRpcs?: string[];
      }[];
    }>("plugin.list", state.workspace ? { workspace: state.workspace } : {});
    pluginUiPanels = (res.plugins ?? [])
      .filter((p): p is typeof p & { uiUrl: string } => Boolean(p.uiUrl))
      .map((p) => ({
        id: p.id,
        title: p.uiTitle || p.id,
        uiUrl: p.uiUrl,
        slot: p.uiSlot ?? "dialog",
        allowedRpcs: p.uiAllowedRpcs ?? [],
      }));
    const fftEnabled = pluginUiPanels.some((p) => p.id === BUILTIN_FFT_PLUGIN_ID);
    const fftTab = byId("tab-fft");
    if (fftTab) fftTab.hidden = !fftEnabled;
    selectionCapsule?.setFftAvailable(fftEnabled);
    if (!fftEnabled && drawerCtrl.activeNative() === "fft") drawerCtrl.close();
    pluginDrawerHost.syncPanels(pluginUiPanels.filter((p) => p.id !== BUILTIN_FFT_PLUGIN_ID));
    updateDerivedBadge(state);
  } catch {
    // Plugin UI panels optional
  }
}

const seriesActions = createSeriesActions({
  client,
  state,
  scheduler: queryCtrl.scheduler,
  loadSeries: () => queryCtrl.loadSeries(),
  requestRefresh: () => queryCtrl.requestRefresh(),
  rebuild: () => rebuild(),
  openExportPopover: () => exportUi?.openPopover(),
  syncPresetDirty: () => presetController?.syncDirtyIndicator(),
  onRangeSelected: (trackName) => selectionCapsule?.reveal(trackName),
});

const selectionCapsule: SelectionCapsuleController | null = mountSelectionCapsule(
  byId("tracks-workspace"),
  state,
  {
    onZoom: (t0, t1) => {
      seriesActions.zoomToRange(t0, t1);
      selectionCapsule?.sync();
    },
    onFftRange: (seriesId) => {
      drawerCtrl.openNative("fft");
      fftDock?.focusRange(seriesId);
    },
    onPinRange: (t0, t1) => {
      if (state.previewRunId) return void pinCursors(client, state);
      addPin(state, t0);
      addPin(state, t1);
      queryCtrl.scheduler.invalidate("readouts", "inspector", "overlays");
    },
    onExportRange: () => exportUi?.openPopover("cursors"),
    onDismiss: () => undefined,
  },
);

const recordingUi = createRecordingUi({
  client,
  state,
  applyEvent: (ev) => statusSync.applyEvent(ev),
  loadSeries: () => queryCtrl.loadSeries(),
  rebuild,
  fitAllHistory: () => seriesActions.fitAllHistory(),
  resetStreamRenderEnd: () => queryCtrl.resetStreamRenderEnd(),
  setMeasureText,
  openExportPopover: () => exportUi?.openPopover(),
  onRunsUpdated: (runs) => topChrome.renderEmptyRuns(runs),
  onModeChanged: () => topChrome.syncModePill(),
  onMountDerived: mountDerivedResult,
});

const statusSync = createStatusSync({
  client,
  state,
  getPendingOpenTarget: () => pendingOpenTarget,
  consumePendingOpenTarget: () => {
    const target = pendingOpenTarget;
    pendingOpenTarget = null;
    return target;
  },
  syncSourceDropdown: () => recordingUi.syncSourceDropdown(),
  refreshRecordingsList: () => recordingUi.refreshRecordingsList(),
  showSessionBanner: (opts) => recordingUi.showSessionBanner(opts),
  openRecordingSource: (target) => recordingUi.openRecordingSource(target),
  loadSeries: () => queryCtrl.loadSeries(),
  requestRefresh: () => queryCtrl.requestRefresh(),
  resetStreamRenderEnd: () => queryCtrl.resetStreamRenderEnd(),
  wakeScheduler: () => queryCtrl.scheduler.wake(),
  openExportPopover: () => exportUi?.openPopover(),
  refreshPresetsFromServer: () => presetController?.refreshFromServer(),
  renderRttSignals: () => renderRttSignalsDrawer(state, seriesActions.legendCallbacks),
  onStatusSynced: (device) => topChrome.syncModePill(device),
});

const topChrome = createTopChrome({
  state,
  onOpenRun: (dir) => void recordingUi.openRecordingSource(dir),
  onBackToLive: () => void recordingUi.openRecordingSource("live"),
  onOpenAnalysis: (dir) => {
    void import("./analysis/Panel").then(({ showAnalysis }) =>
      showAnalysis(
        client,
        [...recordingUi.getRuns()],
        dir ?? state.offlineView?.dir,
        mountDerivedResult,
      ),
    );
  },
});

const commandPalette = createCommandPalette({
  client,
  state,
  getRuns: () => recordingUi.getRuns(),
  onAddExpression: async (expr, mode = "auto") => {
    try {
      if (mode === "rtt") {
        await client.call("rtt.plot", { rttSignal: expr, group: null });
      } else {
        await addSignalExpr(client, state, expr, mode, null);
        state.exprHistory = [expr, ...state.exprHistory.filter((x) => x !== expr)].slice(0, 24);
        saveExprHistory(state.exprHistory);
        updateSuggestions(state);
      }
      await queryCtrl.loadSeries();
    } catch (error) {
      setMeasureText(String(error));
    }
  },
  onSelectSource: (target) => recordingUi.openRecordingSource(target),
  onOpenPresets: () => byId("preset-btn")?.click(),
  onOpenExport: () => exportUi?.openPopover(),
  onOpenAnalysis: () => byId("preview-analysis")?.click(),
  onOpenBundle: () => byId("preview-bundle")?.click(),
  onOpenTools: () => byId("preview-tools")?.click(),
  onOpenPlugins: () => byId("timeline-plugins-btn")?.click(),
  onFitHistory: () => seriesActions.fitAllHistory(),
  onSelectSurface: (surface) => workbenchCtrl?.selectSurface(surface),
  onSetSplit: (split) => workbenchCtrl?.setSplit(split),
  onOpenFft: () => {
    workbenchCtrl?.selectSurface("timeline");
    drawerCtrl.openNative("fft");
  },
  onToggleHelp: () => {
    const help = byId("help-modal");
    if (help) help.hidden = !help.hidden;
  },
  onToggleLanguage: toggleLocale,
});

bindTrackLayoutObserver(() => queryCtrl.scheduler.invalidate("layout"));

function rebuild(): void {
  queryCtrl.resetStreamRenderEnd();
  state.lastFollowQueryKey = "";
  state.canvasTheme = themeManager.getCanvasTheme();
  rebuildTracks(state, seriesActions.legendCallbacks, seriesActions.interactionCallbacks);
  notifyDocks("series");
  selectionCapsule?.sync();
  updateSuggestions(state);
  presetController?.syncDirtyIndicator();
  presetController?.renderEmptyQuickLaunch();
  queryCtrl.scheduler.wake();
}

const newTrackDrop = byId("new-track-drop");
const tracksScroll = byId("tracks-scroll");
for (const zone of [newTrackDrop, tracksScroll]) {
  if (!zone) continue;
  const ignoreRow = (e: Event) =>
    zone === tracksScroll && Boolean((e.target as HTMLElement).closest(".track-row"));
  zone.addEventListener("dragover", (e) => {
    if (!state.dragging || ignoreRow(e)) return;
    e.preventDefault();
    newTrackDrop?.classList.add("is-hovered");
  });
  zone.addEventListener("dragleave", () => newTrackDrop?.classList.remove("is-hovered"));
  zone.addEventListener("drop", (e) => {
    if (ignoreRow(e)) return;
    e.preventDefault();
    newTrackDrop?.classList.remove("is-hovered", "is-active");
    if (!state.dragging) return;
    if (state.dragging.kind === "series") {
      void seriesActions.moveSeriesToTrack(state.dragging.seriesId, null);
    } else {
      void seriesActions.plotRttSignalToTrack(state.dragging.signalName, null);
    }
    state.dragging = null;
  });
}

const sharedAxisCanvas = byId<HTMLCanvasElement>("shared-axis-canvas");
if (sharedAxisCanvas) {
  attachSharedAxisInteractions(sharedAxisCanvas, state, () =>
    queryCtrl.scheduler.invalidate("readouts", "inspector", "overlays"),
  );
}

attachOverviewScrubber(state, (center) => {
  stopFollowing(state);
  state.viewEnd = center + spanSeconds(state.division) * 0.5;
  syncFollowButton(state);
  queryCtrl.requestRefresh();
});

const minimalNonTimeline =
  isMinimalChrome(window.location.search) &&
  resolveInitialSurface(
    window.location.pathname,
    window.location.search,
    document.body.dataset.initialSurface,
  ) !== "timeline";

if (!minimalNonTimeline) {
  statusSync.wireClientEvents();
  const prevOnConnection = client.onConnection;
  client.onConnection = (connected) => {
    prevOnConnection(connected);
    lastLiveOverlayRev = lastExternalSeriesRev = -1;
    if (connected) void pollPluginUiPanels();
  };
}

themeManager.onChange((newCanvasTheme) => {
  state.canvasTheme = newCanvasTheme;
  const select = byId<HTMLSelectElement>("theme-select");
  if (select) select.value = themeManager.getPreference();
  syncNavLinks();
  rebuild();
  notifyDocks("theme");
});

exportUi = new ExportUiController(state, {
  zoomToRange: seriesActions.zoomToRange,
  setMeasureText,
});

presetController = new PresetController(client, state, {
  loadSeries: queryCtrl.loadSeries,
  refresh: queryCtrl.refresh,
  rebuild,
  showRateReply: (rate) => showRate(rate, state),
  setMeasureText,
});

wireToolbar(client, state, themeManager, {
  loadSeries: queryCtrl.loadSeries,
  refresh: queryCtrl.refresh,
  rebuild,
  fitAllHistory: seriesActions.fitAllHistory,
  resizeAll: () => queryCtrl.scheduler.invalidate("layout"),
  clearCursors: seriesActions.clearCursors,
  zoomToRange: seriesActions.zoomToRange,
  onFilterChanged: () => applySeriesFilter(state),
  onAppearanceChanged: () => {
    syncTracksAppearance(state);
    presetController?.syncDirtyIndicator();
  },
  drawer: drawerCtrl,
  onOpenExport: () => exportUi?.openPopover(),
  onRateChanged: () => {
    presetController?.syncDirtyIndicator();
    topChrome.syncModePill();
  },
  onSelectSource: (target) => {
    topChrome.closeAllPopovers();
    void recordingUi.openRecordingSource(target);
  },
  onRecordingStopped: () => void recordingUi.refreshRecordingsList(),
});

byId("session-banner-close")?.addEventListener("click", () => recordingUi.hideSessionBanner());
byId("empty-focus-expr")?.addEventListener("click", () => byId("expr")?.focus());
byId("empty-open-rtt")?.addEventListener("click", () => byId("tab-rtt")?.click());
byId("empty-open-presets")?.addEventListener("click", () => byId("preset-btn")?.click());

const openPluginsModal = () =>
  openPluginsManagerModal(client, state.workspace, async () => {
    await pollPluginUiPanels();
  });
byId("timeline-plugins-btn")?.addEventListener("click", openPluginsModal);

workbenchCtrl = initWorkbenchController({
  client,
  getWorkspace: () => state.workspace,
  onTimelineLayoutNeeded: () => {
    queryCtrl.scheduler.invalidate("layout", "waveforms", "overlays");
    queryCtrl.scheduler.wake();
  },
  onCloseTopChrome: () => topChrome.closeAllPopovers(),
  onOpenCommandPalette: () => commandPalette.open(),
  onOpenPlugins: openPluginsModal,
  onPlotChanged: () => void queryCtrl.loadSeries(),
});

onLocaleChange(() => {
  workbenchLocaleSignal.value++;
  syncFollowButton(state);
  syncRecordButton(state, state.recording);
  renderHelpModal();
  recordingUi.syncSourceDropdown();
  topChrome.syncModePill();
  topChrome.renderEmptyRuns(recordingUi.getRuns());
  presetController?.syncDirtyIndicator();
  presetController?.renderPopoverList();
  presetController?.renderEmptyQuickLaunch();
  renderRttSignalsDrawer(state, seriesActions.legendCallbacks);
  updateEventsUi(state, (ev) => {
    stopFollowing(state);
    state.viewEnd = ev.t + spanSeconds(state.division) * 0.5;
    queryCtrl.requestRefresh();
  });
  const layoutBtn = byId("layout-mode");
  if (layoutBtn)
    layoutBtn.textContent = t(state.splitLanes ? "tl.layout.split" : "tl.layout.grouped");
  rebuild();
  pluginDrawerHost.refreshLocale();
  notifyDocks("theme");
  queryCtrl.scheduler.invalidate("inspector");
  void statusSync.refreshStatus();
});

function syncWorkspaceParam(ws: string): boolean {
  if (state.workspace === ws) return false;
  state.workspace = ws;
  const url = new URL(window.location.href);
  url.searchParams.set("workspace", ws);
  window.history.replaceState(null, "", url.toString());
  syncNavLinks();
  return true;
}

window.addEventListener("message", (event) => {
  const msg = event.data as { type?: string; target?: string; workspace?: string } | null;
  if (!msg || typeof msg !== "object") return;
  if (msg.type === "haltd:open-recording" && typeof msg.target === "string") {
    if (msg.workspace) state.workspace = msg.workspace;
    void recordingUi.openRecordingSource(msg.target);
  } else if (msg.type === "haltd:reload-series") {
    if (typeof msg.workspace === "string") syncWorkspaceParam(msg.workspace);
    void queryCtrl.loadSeries();
    void presetController?.refreshFromServer(true);
  } else if (msg.type === "haltd:set-workspace" && typeof msg.workspace === "string") {
    if (syncWorkspaceParam(msg.workspace)) {
      void presetController?.refreshFromServer();
      void recordingUi.refreshRecordingsList();
    }
  }
});

wireKeyboardShortcuts({
  state,
  scheduler: queryCtrl.scheduler,
  requestRefresh: queryCtrl.requestRefresh,
  fitAllHistory: seriesActions.fitAllHistory,
  clearCursors: seriesActions.clearCursors,
  removeSignal: seriesActions.removeSignal,
  toggleSignalHide: seriesActions.toggleSignalHide,
  toggleSignalSolo: seriesActions.toggleSignalSolo,
  autoScaleTrackY: seriesActions.autoScaleTrackY,
  closePresetPopover: () => presetController?.closePopover(),
  closeExportPopover: () => exportUi?.closePopover(),
  openCommandPalette: () => {
    topChrome.closeAllPopovers();
    commandPalette.open();
  },
  closeTopChrome: () => {
    if (commandPalette.isOpen()) {
      commandPalette.close();
      return true;
    }
    if (topChrome.hasOpenPopover()) {
      topChrome.closeAllPopovers();
      return true;
    }
    if (selectionCapsule?.isOpen()) {
      selectionCapsule.dismiss();
      return true;
    }
    return false;
  },
});

const roTargets = [byId("tracks-workspace"), byId("tracks-scroll")].filter(
  Boolean,
) as HTMLElement[];
if (roTargets.length > 0) {
  const ro = new ResizeObserver(() => queryCtrl.scheduler.invalidate("layout"));
  for (const el of roTargets) ro.observe(el);
}
document.addEventListener("visibilitychange", () => {
  if (!document.hidden) queryCtrl.scheduler.wake();
});

syncDivisionControls(state);
updateSuggestions(state);
client.connect();
notifyHostBridgeReady();
if (!minimalNonTimeline) {
  setInterval(() => void statusSync.refreshStatus(), STATUS_MS);
  setInterval(() => {
    if (state.recording) syncRecordButton(state, true);
  }, 500);
  setInterval(() => {
    pollRttSignals(client, state, () =>
      renderRttSignalsDrawer(state, seriesActions.legendCallbacks),
    );
    void pollLiveDerivedOverlays();
  }, STATUS_MS);
  setInterval(() => void pollPluginUiPanels(), 5000);
}
