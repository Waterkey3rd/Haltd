/**
 * Single reactive `@preact/signals` store & controller facade for the Timeline
 * workbench, uniting headless data controllers, `UiExtensionRegistry`, and
 * `PluginRuntimeCoordinator` under one source of truth.
 */

import { type Signal, signal } from "@preact/signals";
import { Client, type TimelineEvent } from "../client";
import { t, toggleLocale } from "../i18n";
import type { FloatingMenuState } from "../kit/ui";
import type { RunEntry } from "../protocol";
import { openPluginsManagerModal } from "../shared/pluginsManager";
import { ThemeManager, type ThemePreference } from "../theme";
import {
  activeSurfaceSignal,
  isMinimalChrome,
  nextSplitSurface,
  resolveInitialSurface,
  type SplitSurface,
  splitSurfaceSignal,
  syncUrlForSurface,
  type WorkbenchSurface,
  workbenchLocaleSignal,
} from "../workbench/surface";
import type { OperatorResult } from "./analysis/model";
import { requestControl } from "./brokerControl";
import { buildContextMenu } from "./contextMenu";
import { bindCursorInspectorSink } from "./cursorInspector";
import { mountOfflineDerivedOnTimeline } from "./derivedView";
import type { ExportRangeMode } from "./exportCsv";
import { bindCanvasExtensionRegistry } from "./extensions/pluginAnnotations";
import { installGlobalUiApi, UiExtensionRegistry } from "./extensions/registry";
import { startTimelineLifecycle } from "./lifecycle";
import { FOLLOW_LAG_S, spanSeconds } from "./math";
import {
  addSignalExpr,
  bindStatusMessageSink,
  draftSignals,
  editDraft,
  pinCursors,
  statusMessage,
  toggleRecord,
} from "./planDraft";
import type { HostContextReason, PluginHostActions } from "./plugins/bridge";
import type { PluginUiEntry } from "./plugins/permissions";
import { BUILTIN_FFT_PLUGIN_ID, PluginRuntimeCoordinator } from "./plugins/pluginRuntime";
import { PresetController, type PresetSnapshot } from "./presets";
import { createQueryController, type QueryController } from "./queryController";
import {
  createRecordingUi,
  type RecordingUiController,
  type SessionBannerOpts,
} from "./recordingUi";
import { createSeriesActions, type SeriesActions } from "./seriesActions";
import {
  addPin,
  createInitialState,
  nowSeconds,
  saveExprHistory,
  type TimelineState,
} from "./state";
import { type ConnectionTone, createStatusSync, type StatusSyncController } from "./statusSync";
import { exportPngSnapshot, type RateReply, stopFollowing } from "./toolbar";
import { repaintTracksAppearance } from "./tracks";

export { BUILTIN_FFT_PLUGIN_ID };
export type PopoverKind = null | "mode" | "more" | "presets" | "export" | "events";

const bumpSig = (sig: Signal<number>): void => {
  sig.value = sig.peek() + 1;
};

export class TimelineStore {
  readonly themeManager = new ThemeManager();
  readonly client = new Client();
  readonly registry = new UiExtensionRegistry();
  readonly state: TimelineState;
  readonly minimalNonTimeline: boolean;

  readonly uiRev = signal(0);
  readonly tracksRev = signal(0);
  readonly localeTick = workbenchLocaleSignal;
  readonly activeSurface = activeSurfaceSignal;
  readonly splitSurface = splitSurfaceSignal;
  readonly activePluginSurface = signal<string | null>(null);

  readonly activePopover = signal<PopoverKind>(null);
  readonly presetFocusSave = signal(false);
  readonly exportPreferredRange = signal<ExportRangeMode | undefined>(undefined);
  readonly activeDrawer = signal<string | null>(null);
  readonly helpOpen = signal(false);
  readonly cmdPalette = signal<{ open: boolean; initialQuery: string; seq: number }>({
    open: false,
    initialQuery: "",
    seq: 0,
  });
  readonly contextMenu = signal<FloatingMenuState | null>(null);
  readonly pluginDialog = signal<PluginUiEntry | null>(null);

  readonly connection = signal<{ text: string; tone: ConnectionTone }>({
    text: t("tl.status.connecting"),
    tone: "reconnecting",
  });
  readonly deviceLabel = signal("");
  readonly rates = signal<{ text: string; title: string }>({ text: "", title: "" });
  readonly statusNotice = signal("");
  readonly measureText = signal("");
  readonly rateReply = signal<RateReply>({ rateHz: 1000, maxHz: 1000 });
  readonly runs = signal<readonly RunEntry[]>([]);
  readonly presets = signal<PresetSnapshot>({ presets: [], activePreset: null, sourcePath: null });
  readonly sessionBanner = signal<SessionBannerOpts | null>(null);
  readonly dragging = signal(false);
  readonly addMode = signal("auto");
  readonly addGroup = signal("");

  readonly pluginPanels = signal<readonly PluginUiEntry[]>([]);
  readonly fftEnabled = signal(true);
  readonly fftNotify = signal<{ seq: number; reason: HostContextReason }>({
    seq: 0,
    reason: "init",
  });
  readonly fftFocusReq = signal<{ seq: number; seriesId: number | null }>({
    seq: 0,
    seriesId: null,
  });
  readonly capsuleTick = signal(0);
  readonly capsuleDismissedKey = signal("");
  readonly capsulePreferredTrack = signal<string | null>(null);
  readonly cursorInspectorTick = signal(0);
  readonly derivedTick = signal(0);
  readonly recordTick = signal(0);

  readonly queryCtrl: QueryController;
  readonly seriesActions: SeriesActions;
  readonly recordingUi: RecordingUiController;
  readonly statusSync: StatusSyncController;
  readonly presetController: PresetController;
  readonly plugins: PluginRuntimeCoordinator;

  private pendingOpenTarget: string | null = null;
  private lastTableViewportUpdate = 0;
  private exprInputEl: HTMLInputElement | null = null;

  constructor() {
    this.state = createInitialState(this.themeManager.getCanvasTheme());
    const qs = new URLSearchParams(window.location.search);
    this.state.workspace = qs.get("workspace")?.trim() || null;
    this.pendingOpenTarget = qs.get("open")?.trim() || null;

    const initialSurface = resolveInitialSurface(
      window.location.pathname,
      window.location.search,
      document.body.dataset.initialSurface,
    );
    this.activeSurface.value = initialSurface;
    if (isMinimalChrome(window.location.search)) document.body.dataset.chrome = "minimal";
    this.minimalNonTimeline =
      isMinimalChrome(window.location.search) && initialSurface !== "timeline";

    bindCanvasExtensionRegistry(this.registry);
    installGlobalUiApi(this.registry);
    bindStatusMessageSink((text) => {
      this.statusNotice.value = text;
    });
    bindCursorInspectorSink(this.client, (text) => {
      this.measureText.value = text;
      bumpSig(this.cursorInspectorTick);
    });

    this.queryCtrl = createQueryController({
      client: this.client,
      state: this.state,
      onRebuild: () => this.rebuild(),
      onRttSignalsChanged: () => this.bumpUi(),
      onLayoutChanged: () => {
        this.notifyDocks("view");
        this.syncCapsule();
      },
      onLiveTick: () => {
        this.notifyDocks("live");
        const now = performance.now();
        if (now - this.lastTableViewportUpdate >= 150) {
          this.lastTableViewportUpdate = now;
          if (this.activeDrawer.peek() === "derived") bumpSig(this.derivedTick);
        }
      },
      onViewChanged: () => {
        this.notifyDocks("view");
        if (this.activeDrawer.peek() === "derived") bumpSig(this.derivedTick);
        this.syncCapsule();
      },
      onCursorsChanged: () => {
        this.notifyDocks("cursors");
        if (this.activeDrawer.peek() === "derived") bumpSig(this.derivedTick);
        this.syncCapsule();
      },
    });

    this.seriesActions = createSeriesActions({
      client: this.client,
      state: this.state,
      scheduler: this.queryCtrl.scheduler,
      loadSeries: () => this.queryCtrl.loadSeries(),
      requestRefresh: () => this.queryCtrl.requestRefresh(),
      rebuild: () => this.rebuild(),
      onUiChange: () => this.bumpUi(),
      openExportPopover: () => this.openPopover("export"),
      openContextMenu: (req, actions) => {
        this.contextMenu.value = buildContextMenu(this.state, req, actions, this.registry);
      },
      onDragStateChange: (active) => {
        this.dragging.value = active;
      },
      onRangeSelected: (trackName) => this.revealCapsule(trackName),
    });

    this.recordingUi = createRecordingUi({
      client: this.client,
      state: this.state,
      applyEvent: (ev) => this.statusSync.applyEvent(ev),
      loadSeries: () => this.queryCtrl.loadSeries(),
      rebuild: () => this.rebuild(),
      fitAllHistory: () => this.seriesActions.fitAllHistory(),
      resetStreamRenderEnd: () => this.queryCtrl.resetStreamRenderEnd(),
      setMeasureText: (text) => this.setMeasureText(text),
      onRunsUpdated: (runs) => {
        this.runs.value = [...runs];
      },
      onBannerChanged: (banner) => {
        this.sessionBanner.value = banner;
      },
      onModeChanged: () => this.bumpUi(),
      onMountDerived: (res) => this.mountDerivedResult(res),
    });

    this.presetController = new PresetController(this.client, this.state, {
      loadSeries: () => this.queryCtrl.loadSeries(),
      refresh: () => this.queryCtrl.refresh(),
      rebuild: () => this.rebuild(),
      showRateReply: (rate) => {
        this.state.sampleRateHz = rate.rateHz;
        this.rateReply.value = rate;
        this.bumpUi();
      },
      setMeasureText: (text) => this.setMeasureText(text),
      getRateHz: () => this.rateReply.peek().rateHz,
      onChange: (snap) => {
        this.presets.value = snap;
        this.bumpUi();
      },
      onApplied: () => {
        if (this.activePopover.peek() === "presets") this.activePopover.value = null;
      },
    });

    this.statusSync = createStatusSync({
      client: this.client,
      state: this.state,
      getPendingOpenTarget: () => this.pendingOpenTarget,
      consumePendingOpenTarget: () => {
        const target = this.pendingOpenTarget;
        this.pendingOpenTarget = null;
        return target;
      },
      refreshRecordingsList: () => this.recordingUi.refreshRecordingsList(),
      showSessionBanner: (opts) => this.recordingUi.showSessionBanner(opts),
      openRecordingSource: (target) => this.recordingUi.openRecordingSource(target),
      loadSeries: () => this.queryCtrl.loadSeries(),
      requestRefresh: () => this.queryCtrl.requestRefresh(),
      resetStreamRenderEnd: () => this.queryCtrl.resetStreamRenderEnd(),
      wakeScheduler: () => this.queryCtrl.scheduler.wake(),
      openExportPopover: () => this.openPopover("export"),
      refreshPresetsFromServer: () => this.presetController.refreshFromServer(),
      onStatusSynced: (device) => {
        if (device !== undefined) this.deviceLabel.value = device;
        this.bumpUi();
      },
      onConnectionChanged: (text, tone) => {
        this.connection.value = { text, tone };
      },
      onRatesChanged: (text, title) => {
        this.rates.value = { text, title };
      },
      onRateReply: (rate) => {
        this.rateReply.value = rate;
        this.bumpUi();
      },
      onRecordChanged: () => {
        bumpSig(this.recordTick);
        this.bumpUi();
      },
      onFollowChanged: () => this.bumpUi(),
      onEventsChanged: () => this.bumpUi(),
      onMeasureText: (text) => this.setMeasureText(text),
    });

    this.plugins = new PluginRuntimeCoordinator({
      client: this.client,
      state: this.state,
      registry: this.registry,
      jumpToTime: (tSec) => this.jumpToTime(tSec),
      focusSpan: (s, e) => this.seriesActions.interactionCallbacks.onFocusSpan(s, e),
      setCursors: (a, b) => {
        this.state.cursorA = a;
        this.state.cursorB = b;
        this.queryCtrl.scheduler.invalidate("readouts", "inspector", "overlays");
      },
      selectSeries: (seriesId) => {
        const match = this.state.series.find((s) => s.seriesId === seriesId);
        if (match) this.seriesActions.selectSignal(match, match.group ?? "default");
      },
      openDrawer: (tabId) => this.openDrawer(tabId),
      closeDrawer: () => this.closeDrawer(),
      activeDrawer: () => this.activeDrawer.peek(),
      openSurface: (id) => this.openAnySurface(id),
      activePluginSurface: () => this.activePluginSurface.peek(),
      clearPluginSurface: () => {
        this.activePluginSurface.value = null;
      },
      openPluginDialog: (panel) => {
        this.pluginDialog.value = panel;
      },
      onFftEnabledChanged: (enabled) => {
        this.fftEnabled.value = enabled;
      },
      onPluginPanelsChanged: (panels) => {
        this.pluginPanels.value = panels;
      },
      getPluginPanels: () => this.pluginPanels.peek(),
      loadSeries: () => this.queryCtrl.loadSeries(),
      rebuild: () => this.rebuild(),
      invalidateOverlays: () => this.queryCtrl.scheduler.invalidate("overlays"),
      bumpDerived: () => bumpSig(this.derivedTick),
      bumpUi: () => this.bumpUi(),
    });

    this.registry.onOverlaysChanged(() => this.queryCtrl.scheduler.invalidate("overlays"));
    this.registry.onThemeChanged(() => this.applyEffectiveCanvasTheme());
  }

  get pluginHostActions(): PluginHostActions {
    return this.plugins.hostActions;
  }

  registerPluginIframe(pluginId: string, iframe: HTMLIFrameElement | null): void {
    this.plugins.registerIframe(pluginId, iframe);
  }

  bindExprInput(el: HTMLInputElement | null): void {
    this.exprInputEl = el;
  }

  focusExprInput(): void {
    this.selectSurface("timeline");
    this.exprInputEl?.focus();
  }

  bumpUi = () => bumpSig(this.uiRev);
  setMeasureText = (text: string) => {
    this.measureText.value = text;
  };

  applyEffectiveCanvasTheme(): void {
    this.state.canvasTheme = this.registry.applyCanvasThemePatches(
      this.themeManager.getCanvasTheme(),
    );
    repaintTracksAppearance(this.state);
    this.notifyDocks("theme");
  }

  rebuild(): void {
    this.queryCtrl.resetStreamRenderEnd();
    this.state.lastFollowQueryKey = "";
    this.state.canvasTheme = this.registry.applyCanvasThemePatches(
      this.themeManager.getCanvasTheme(),
    );
    if (
      this.state.soloSeriesId !== null &&
      !this.state.series.some((s) => s.seriesId === this.state.soloSeriesId)
    ) {
      this.state.soloSeriesId = null;
    }
    if (
      this.state.selectedSeriesId !== null &&
      !this.state.series.some((s) => s.seriesId === this.state.selectedSeriesId)
    ) {
      this.state.selectedSeriesId = this.state.series[0]?.seriesId ?? null;
    }
    bumpSig(this.tracksRev);
    this.bumpUi();
    this.notifyDocks("series");
    this.syncCapsule();
    this.queryCtrl.scheduler.wake();
  }

  notifyDocks(reason: HostContextReason): void {
    if (this.activeDrawer.peek() === "fft") {
      this.fftNotify.value = { seq: this.fftNotify.peek().seq + 1, reason };
    }
    this.plugins.notifyIframes(reason);
  }

  syncCapsule(): void {
    if (
      (this.state.cursorA === null || this.state.cursorB === null) &&
      this.capsuleDismissedKey.peek() !== ""
    ) {
      this.capsuleDismissedKey.value = "";
    }
    bumpSig(this.capsuleTick);
  }

  revealCapsule(trackName: string | null = null): void {
    this.capsuleDismissedKey.value = "";
    if (trackName !== null) this.capsulePreferredTrack.value = trackName;
    bumpSig(this.capsuleTick);
  }

  dismissCapsule(): void {
    const a = this.state.cursorA;
    const b = this.state.cursorB;
    this.capsuleDismissedKey.value =
      a !== null && b !== null && Math.abs(b - a) > 1e-9
        ? `${Math.min(a, b).toFixed(6)}..${Math.max(a, b).toFixed(6)}`
        : "__dismissed__";
    bumpSig(this.capsuleTick);
  }

  openPopover(
    kind: Exclude<PopoverKind, null>,
    opts?: { exportRange?: ExportRangeMode; focusSave?: boolean },
  ): void {
    this.exportPreferredRange.value = opts?.exportRange;
    this.presetFocusSave.value = Boolean(opts?.focusSave);
    this.activePopover.value = kind;
    if (kind === "presets") void this.presetController.refreshFromServer();
  }

  togglePopover(kind: Exclude<PopoverKind, null>): void {
    if (this.activePopover.peek() === kind) this.activePopover.value = null;
    else this.openPopover(kind);
  }

  closePopovers = () => {
    this.activePopover.value = null;
  };

  openDrawer(tabId: string): void {
    this.selectSurface("timeline");
    this.activeDrawer.value = tabId;
    if (tabId === "cursors") this.queryCtrl.scheduler.invalidate("inspector");
    else if (tabId === "derived") bumpSig(this.derivedTick);
    else if (tabId === "fft") {
      this.fftNotify.value = { seq: this.fftNotify.peek().seq + 1, reason: "view" };
    }
    this.queryCtrl.scheduler.invalidate("layout");
  }

  toggleDrawer(tabId: string): void {
    if (this.activeDrawer.peek() === tabId) this.closeDrawer();
    else this.openDrawer(tabId);
  }

  closeDrawer(): void {
    if (this.activeDrawer.peek() === null) return;
    this.activeDrawer.value = null;
    this.queryCtrl.scheduler.invalidate("layout");
  }

  openFftRange(seriesId?: number | null): void {
    this.openDrawer("fft");
    this.fftFocusReq.value = { seq: this.fftFocusReq.peek().seq + 1, seriesId: seriesId ?? null };
  }

  openCommandPalette(initialQuery = ""): void {
    this.closePopovers();
    this.cmdPalette.value = { open: true, initialQuery, seq: this.cmdPalette.peek().seq + 1 };
  }

  closeCommandPalette(): void {
    this.cmdPalette.value = { ...this.cmdPalette.peek(), open: false };
  }

  selectSurface(next: WorkbenchSurface): void {
    this.activePluginSurface.value = null;
    if (this.activeSurface.peek() === next) return;
    this.activeSurface.value = next;
    syncUrlForSurface(next);
    this.closePopovers();
    if (next === "timeline") {
      this.queryCtrl.scheduler.invalidate("layout", "waveforms", "overlays");
      this.queryCtrl.scheduler.wake();
    }
  }

  selectPluginSurface(surfaceId: string): void {
    this.closePopovers();
    this.activePluginSurface.value = surfaceId;
  }

  openAnySurface(id: string): void {
    if (id === "timeline" || id === "console" || id === "watch" || id === "info") {
      this.selectSurface(id);
    } else {
      this.selectPluginSurface(id);
    }
  }

  setSplit(next: SplitSurface): void {
    this.activePluginSurface.value = null;
    this.splitSurface.value = next;
    if (this.activeSurface.peek() !== "timeline" && next !== null) {
      this.selectSurface("timeline");
    } else {
      this.queryCtrl.scheduler.invalidate("layout", "waveforms", "overlays");
      this.queryCtrl.scheduler.wake();
    }
  }

  cycleSplit = () => this.setSplit(nextSplitSurface(this.splitSurface.peek()));

  toggleFollow(): void {
    this.state.followLive = !this.state.followLive;
    this.state.clockPll.reset();
    if (this.state.followLive) this.state.viewEnd = nowSeconds(this.state) - FOLLOW_LAG_S;
    this.bumpUi();
    void this.queryCtrl.refresh();
  }

  setDivision(division: number): void {
    this.state.division = division;
    this.bumpUi();
    void this.queryCtrl.refresh();
  }

  async setSampleRate(rateHz: number): Promise<void> {
    try {
      await editDraft(this.client, this.state, draftSignals(this.state), rateHz);
      const rate = await this.client.call<RateReply>("timeline.rate");
      this.rateReply.value = this.state.lastConnectedTarget
        ? rate
        : { ...rate, rateHz: this.state.sampleRateHz };
      await this.queryCtrl.loadSeries();
      this.bumpUi();
    } catch (error) {
      statusMessage(String(error));
      this.bumpUi();
    }
  }

  async toggleRecording(): Promise<void> {
    await toggleRecord(this.client, this.state, {
      syncRecordButton: (active) => {
        this.state.recording = active;
        bumpSig(this.recordTick);
        this.bumpUi();
      },
      syncFollowButton: () => this.bumpUi(),
      stopFollowing: () => stopFollowing(this.state, () => this.bumpUi()),
      loadSeries: () => this.queryCtrl.loadSeries(),
      onRecordingStopped: () => void this.recordingUi.refreshRecordingsList(),
    });
  }

  async addExpression(
    expr: string,
    mode = this.addMode.peek(),
    group: string | null = this.addGroup.peek().trim() || null,
  ): Promise<void> {
    const trimmed = expr.trim();
    if (!trimmed) return;
    try {
      if (mode === "rtt") {
        await this.client.call("rtt.plot", { rttSignal: trimmed, group });
      } else {
        await addSignalExpr(this.client, this.state, trimmed, mode, group);
        this.state.exprHistory = [
          trimmed,
          ...this.state.exprHistory.filter((x) => x !== trimmed),
        ].slice(0, 24);
        saveExprHistory(this.state.exprHistory);
      }
      await this.queryCtrl.loadSeries();
    } catch (error) {
      statusMessage(String(error));
      this.setMeasureText(String(error));
    }
  }

  async sendTargetControl(intent: "halt" | "go" | "reset"): Promise<void> {
    if (this.state.pendingControl || this.state.requestingControl) return;
    if (intent === "reset" && !window.confirm(t("tl.reset.confirm"))) return;
    this.state.requestingControl = true;
    try {
      this.state.pendingControl = await requestControl(this.client, intent);
      if (this.state.pendingControl) {
        statusMessage(t("tl.preview.pending", { id: this.state.pendingControl.approvalId }));
      }
    } catch (error) {
      statusMessage(String(error));
    } finally {
      this.state.requestingControl = false;
    }
  }

  toggleSplitLanes(): void {
    this.state.splitLanes = !this.state.splitLanes;
    this.rebuild();
  }

  toggleShowBands(): void {
    this.state.showBands = !this.state.showBands;
    repaintTracksAppearance(this.state);
    this.bumpUi();
  }

  setSeriesFilter(filter: string): void {
    this.state.seriesFilter = filter;
    this.bumpUi();
  }

  showAllSignals(): void {
    this.state.soloSeriesId = null;
    this.state.hidden.clear();
    repaintTracksAppearance(this.state);
    this.bumpUi();
  }

  hideAllSignals(): void {
    this.state.soloSeriesId = null;
    for (const s of this.state.series) this.state.hidden.add(s.seriesId);
    repaintTracksAppearance(this.state);
    this.bumpUi();
  }

  async clearAllSignals(): Promise<void> {
    if (this.state.series.length > 0 && !window.confirm(t("tl.axis.clearConfirm"))) return;
    this.state.soloSeriesId = null;
    this.state.hidden.clear();
    try {
      await editDraft(this.client, this.state, [], this.state.sampleRateHz, true);
    } catch (error) {
      return statusMessage(String(error));
    }
    await this.queryCtrl.loadSeries();
  }

  pinSelectionRange(t0: number, t1: number): void {
    if (this.state.previewRunId) return void pinCursors(this.client, this.state);
    addPin(this.state, t0);
    addPin(this.state, t1);
    this.queryCtrl.scheduler.invalidate("readouts", "inspector", "overlays");
  }

  jumpToTime(tSec: number): void {
    stopFollowing(this.state, () => this.bumpUi());
    this.state.sampleCursor = tSec;
    this.state.sampleCursorPinned = true;
    this.state.viewEnd = tSec + spanSeconds(this.state.division) * 0.5;
    this.queryCtrl.requestRefresh();
    this.queryCtrl.scheduler.invalidate("inspector", "overlays");
  }

  jumpToEvent(ev: TimelineEvent): void {
    stopFollowing(this.state, () => this.bumpUi());
    this.state.viewEnd = ev.t + spanSeconds(this.state.division) * 0.5;
    this.closePopovers();
    this.queryCtrl.requestRefresh();
  }

  exportPng(): void {
    exportPngSnapshot(this.state, this.connection.peek().text, this.measureText.peek(), (text) =>
      this.setMeasureText(text),
    );
  }

  openPluginsModal(): void {
    this.closePopovers();
    openPluginsManagerModal(this.client, this.state.workspace, async () => {
      await this.plugins.pollPluginUiPanels();
    });
  }

  setThemePreference(pref: ThemePreference): void {
    this.themeManager.setPreference(pref);
    this.bumpUi();
  }

  toggleLanguage = () => toggleLocale();

  mountDerivedResult(result: OperatorResult): void {
    const bounds = mountOfflineDerivedOnTimeline(this.state, result);
    stopFollowing(this.state, () => this.bumpUi());
    if (bounds.maxSec > bounds.minSec) this.seriesActions.zoomToRange(bounds.minSec, bounds.maxSec);
    else this.state.viewEnd = bounds.maxSec + spanSeconds(this.state.division) * 0.5;
    this.rebuild();
    bumpSig(this.derivedTick);
    this.openDrawer("derived");
    this.queryCtrl.requestRefresh();
  }

  closeTopOverlays(): boolean {
    if (this.cmdPalette.peek().open) {
      this.closeCommandPalette();
      return true;
    }
    if (this.contextMenu.peek()) {
      this.contextMenu.value = null;
      return true;
    }
    if (this.helpOpen.peek()) {
      this.helpOpen.value = false;
      return true;
    }
    if (this.pluginDialog.peek()) {
      this.pluginDialog.value = null;
      return true;
    }
    if (this.activePopover.peek()) {
      this.closePopovers();
      return true;
    }
    const a = this.state.cursorA;
    const b = this.state.cursorB;
    const key =
      a !== null && b !== null && Math.abs(b - a) > 1e-9
        ? `${Math.min(a, b).toFixed(6)}..${Math.max(a, b).toFixed(6)}`
        : "";
    if (key && key !== this.capsuleDismissedKey.peek() && this.state.tracks.length > 0) {
      this.dismissCapsule();
      return true;
    }
    return false;
  }

  syncWorkspaceParam(ws: string): boolean {
    if (this.state.workspace === ws) return false;
    this.state.workspace = ws;
    const url = new URL(window.location.href);
    url.searchParams.set("workspace", ws);
    window.history.replaceState(null, "", url.toString());
    this.bumpUi();
    return true;
  }

  start(): () => void {
    return startTimelineLifecycle(this);
  }
}
