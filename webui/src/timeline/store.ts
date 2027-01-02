/**
 * Unified reactive `@preact/signals` Timeline store and lifecycle coordinator.
 */

import { type Signal, signal } from "@preact/signals";
import { Client, type TimelineEvent } from "../client";
import { notifyHostBridgeReady } from "../core/hostBridge";
import { onLocaleChange, t, toggleLocale } from "../i18n";
import type { FloatingMenuState } from "../kit/ui";
import { connectOperator } from "../operator";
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
import { bindCursorInspectorSink } from "./cursorInspector";
import { mountOfflineDerivedOnTimeline } from "./derivedView";
import type { ExportRangeMode } from "./exportCsv";
import { updateHostImageCapabilities } from "./exportCsv";
import type { PlotCapture } from "./extensions/plotCapture";
import { bindCanvasExtensionRegistry } from "./extensions/pluginAnnotations";
import { installGlobalUiApi, UiExtensionRegistry } from "./extensions/registry";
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
import { QueryController } from "./queryController";
import {
  addPin,
  createInitialState,
  nowSeconds,
  saveExprHistory,
  type TimelineState,
} from "./state";
import {
  type ConnectionTone,
  createStatusSync,
  loadRecordingSource,
  pollRttSignals,
  type StatusSyncController,
} from "./statusSync";
import { exportPngSnapshot, type RateReply, stopFollowing } from "./toolbar";
import { TrackActions } from "./trackActions";
import { repaintTracksAppearance } from "./tracks";

export { BUILTIN_FFT_PLUGIN_ID };
export type PopoverKind = null | "mode" | "more" | "presets" | "export" | "events";

export interface SessionBannerOpts {
  variant: "warn" | "playback";
  badge: string;
  text: string;
  primaryLabel?: string;
  onPrimary?: () => void;
  secondaryLabel?: string;
  onSecondary?: () => void;
}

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
  readonly cmdPalette = signal({ open: false, initialQuery: "", seq: 0 });
  readonly contextMenu = signal<FloatingMenuState | null>(null);
  readonly pluginDialog = signal<PluginUiEntry | null>(null);

  readonly connection = signal<{ text: string; tone: ConnectionTone }>({
    text: t("tl.status.connecting"),
    tone: "reconnecting",
  });
  readonly deviceLabel = signal("");
  readonly rates = signal({ text: "", title: "" });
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
  readonly decoderEnabled = signal(false);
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
  readonly seriesActions: TrackActions;
  readonly statusSync: StatusSyncController;
  readonly presetController: PresetController;
  readonly plugins: PluginRuntimeCoordinator;
  captureSpectrum?: () => PlotCapture | null;

  private pendingOpenTarget: string | null = null;
  private exprInputEl: HTMLInputElement | null = null;
  private readonly surfaceActions = new Map<string, (payload: string) => void>();

  constructor() {
    this.state = createInitialState(this.themeManager.getCanvasTheme());
    const qs = new URLSearchParams(window.location.search);
    this.state.workspace = qs.get("workspace")?.trim() || null;
    this.pendingOpenTarget = qs.get("open")?.trim() || null;

    const initial = resolveInitialSurface(
      window.location.pathname,
      window.location.search,
      document.body.dataset.initialSurface,
    );
    this.activeSurface.value = initial;
    if (isMinimalChrome(window.location.search)) document.body.dataset.chrome = "minimal";
    this.minimalNonTimeline = isMinimalChrome(window.location.search) && initial !== "timeline";

    bindCanvasExtensionRegistry(this.registry);
    installGlobalUiApi(this.registry);
    bindStatusMessageSink((text) => {
      this.statusNotice.value = text;
    });
    bindCursorInspectorSink(this.client, (text) => {
      this.measureText.value = text;
      bumpSig(this.cursorInspectorTick);
    });

    this.queryCtrl = new QueryController(this);
    this.seriesActions = new TrackActions(this);
    this.plugins = new PluginRuntimeCoordinator(this);

    this.presetController = new PresetController(this.client, this.state, {
      loadSeries: () => this.queryCtrl.loadSeries(),
      refresh: () => this.queryCtrl.refresh(),
      rebuild: () => this.rebuild(),
      showRateReply: (rate) => {
        this.state.sampleRateHz = rate.rateHz;
        this.rateReply.value = rate;
        this.bumpUi();
      },
      setMeasureText: this.setMeasureText,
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
      refreshRecordingsList: () => this.refreshRecordingsList(),
      showSessionBanner: (banner) => {
        this.sessionBanner.value = banner;
      },
      openRecordingSource: (target) => this.openRecordingSource(target),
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
      onFollowChanged: this.bumpUi,
      onEventsChanged: this.bumpUi,
      onMeasureText: this.setMeasureText,
    });

    this.registry.onOverlaysChanged(() => this.queryCtrl.scheduler.invalidate("overlays"));
    this.registry.onThemeChanged(() => this.applyEffectiveCanvasTheme());
  }

  get pluginHostActions(): PluginHostActions {
    return this.plugins.hostActions;
  }

  registerPluginIframe = (id: string, iframe: HTMLIFrameElement | null) =>
    this.plugins.registerIframe(id, iframe);
  bindExprInput = (el: HTMLInputElement | null) => {
    this.exprInputEl = el;
  };
  focusExprInput = () => {
    this.selectSurface("timeline");
    this.exprInputEl?.focus();
  };
  bumpUi = () => bumpSig(this.uiRev);
  bumpDerived = () => bumpSig(this.derivedTick);
  setMeasureText = (text: string) => {
    this.measureText.value = text;
  };
  hideSessionBanner = () => {
    this.sessionBanner.value = null;
  };
  closePopovers = () => {
    this.activePopover.value = null;
  };
  closeCommandPalette = () => {
    this.cmdPalette.value = { ...this.cmdPalette.peek(), open: false };
  };
  registerSurfaceAction(surfaceId: string, handler: (payload: string) => void): () => void {
    this.surfaceActions.set(surfaceId, handler);
    return () => {
      if (this.surfaceActions.get(surfaceId) === handler) this.surfaceActions.delete(surfaceId);
    };
  }
  dispatchSurfaceAction(surfaceId: string, payload: string): boolean {
    const fn = this.surfaceActions.get(surfaceId);
    if (!fn) return false;
    fn(payload);
    return true;
  }
  getSplittableSurfaces(): string[] {
    return [
      "console",
      ...this.registry
        .getSurfaces()
        .filter((s) => s.canSplit)
        .map((s) => s.id),
    ];
  }
  cycleSplit = () =>
    this.setSplit(nextSplitSurface(this.splitSurface.peek(), this.getSplittableSurfaces()));
  toggleLanguage = () => toggleLocale();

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
    const has = (id: number | null) =>
      id !== null && this.state.series.some((s) => s.seriesId === id);
    if (!has(this.state.soloSeriesId)) this.state.soloSeriesId = null;
    if (!has(this.state.selectedSeriesId)) {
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
    const { cursorA: a, cursorB: b } = this.state;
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

  openDrawer(tabId: string): void {
    this.selectSurface("timeline");
    this.activeDrawer.value = tabId;
    if (tabId === "cursors") this.queryCtrl.scheduler.invalidate("inspector");
    else if (tabId === "derived") this.bumpDerived();
    else if (tabId === "fft") {
      this.fftNotify.value = { seq: this.fftNotify.peek().seq + 1, reason: "view" };
    }
    this.queryCtrl.scheduler.invalidate("layout");
  }

  toggleDrawer = (tabId: string) =>
    this.activeDrawer.peek() === tabId ? this.closeDrawer() : this.openDrawer(tabId);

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

  selectSurface(next: WorkbenchSurface): void {
    this.activePluginSurface.value = null;
    if (this.activeSurface.peek() === next) return;
    this.activeSurface.value = next;
    const ext = this.registry.getSurfaces().find((s) => s.id === next);
    syncUrlForSurface(next, ext?.path);
    this.closePopovers();
    if (next === "timeline") {
      this.queryCtrl.scheduler.invalidate("layout", "waveforms", "overlays");
      this.queryCtrl.scheduler.wake();
    }
  }

  selectPluginSurface = (id: string) => {
    this.closePopovers();
    this.activePluginSurface.value = id;
  };

  openAnySurface(id: string): void {
    const ext = this.registry.getSurfaces().find((s) => s.id === id);
    if (id === "timeline" || id === "console" || id === "info" || ext?.path) {
      this.selectSurface(id);
    } else {
      this.selectPluginSurface(id);
    }
  }

  setSplit(next: SplitSurface): void {
    this.activePluginSurface.value = null;
    this.splitSurface.value = next;
    if (this.activeSurface.peek() !== "timeline" && next !== null) this.selectSurface("timeline");
    else {
      this.queryCtrl.scheduler.invalidate("layout", "waveforms", "overlays");
      this.queryCtrl.scheduler.wake();
    }
  }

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
    } catch (error) {
      statusMessage(String(error));
    } finally {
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
      syncFollowButton: this.bumpUi,
      stopFollowing: () => stopFollowing(this.state, this.bumpUi),
      loadSeries: () => this.queryCtrl.loadSeries(),
      onRecordingStopped: () => void this.refreshRecordingsList(),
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

  toggleSplitLanes = () => {
    this.state.splitLanes = !this.state.splitLanes;
    this.rebuild();
  };
  toggleShowBands = () => {
    this.state.showBands = !this.state.showBands;
    repaintTracksAppearance(this.state);
    this.bumpUi();
  };
  setSeriesFilter = (filter: string) => {
    this.state.seriesFilter = filter;
    this.bumpUi();
  };
  showAllSignals = () => {
    this.state.soloSeriesId = null;
    this.state.hidden.clear();
    repaintTracksAppearance(this.state);
    this.bumpUi();
  };
  hideAllSignals = () => {
    this.state.soloSeriesId = null;
    for (const s of this.state.series) this.state.hidden.add(s.seriesId);
    repaintTracksAppearance(this.state);
    this.bumpUi();
  };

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
    stopFollowing(this.state, this.bumpUi);
    this.state.sampleCursor = tSec;
    this.state.sampleCursorPinned = true;
    this.state.viewEnd = tSec + spanSeconds(this.state.division) * 0.5;
    this.queryCtrl.requestRefresh();
    this.queryCtrl.scheduler.invalidate("inspector", "overlays");
  }

  jumpToEvent(ev: TimelineEvent): void {
    stopFollowing(this.state, this.bumpUi);
    this.state.viewEnd = ev.t + spanSeconds(this.state.division) * 0.5;
    this.closePopovers();
    this.queryCtrl.requestRefresh();
  }

  exportPng = () =>
    exportPngSnapshot(
      this.state,
      this.connection.peek().text,
      this.measureText.peek(),
      this.setMeasureText,
    );

  openPluginsModal = () => {
    this.closePopovers();
    openPluginsManagerModal(this.client, this.state.workspace, () =>
      this.plugins.pollPluginUiPanels(),
    );
  };

  setThemePreference = (pref: ThemePreference) => {
    this.themeManager.setPreference(pref);
    this.bumpUi();
  };

  async refreshRecordingsList(): Promise<void> {
    try {
      const ws = this.state.workspace ? { workspace: this.state.workspace } : {};
      this.runs.value = (await this.client.call<{ runs: RunEntry[] }>("run.list", ws)).runs;
    } catch {
      // Backend offline
    }
  }

  openAnalysis = (dir?: string) => {
    const runs = [...this.runs.peek()];
    void import("./analysis/Panel").then(({ showAnalysis }) =>
      showAnalysis(this.client, runs, dir ?? this.state.offlineView?.dir ?? runs[0]?.dir, (r) =>
        this.mountDerivedResult(r),
      ),
    );
  };
  openBundle = () => {
    const runs = [...this.runs.peek()];
    void import("./bundle/Panel").then(({ showBundleCompat }) =>
      showBundleCompat(this.client, runs, this.state.offlineView?.dir ?? runs[0]?.dir),
    );
  };
  openTools = () => {
    void import("./tools/Panel").then(({ showControlledTool }) => showControlledTool(this.client));
  };
  openRecordingSource = (target: string) => loadRecordingSource(this, target);

  mountDerivedResult(result: OperatorResult): void {
    const bounds = mountOfflineDerivedOnTimeline(this.state, result);
    stopFollowing(this.state, this.bumpUi);
    if (bounds.maxSec > bounds.minSec) this.seriesActions.zoomToRange(bounds.minSec, bounds.maxSec);
    else this.state.viewEnd = bounds.maxSec + spanSeconds(this.state.division) * 0.5;
    this.rebuild();
    this.bumpDerived();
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
    const { cursorA: a, cursorB: b } = this.state;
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
    const cleanups: Array<() => void> = [];
    if (!this.minimalNonTimeline) {
      this.statusSync.wireClientEvents();
      const prev = this.client.onConnection;
      this.client.onConnection = (connected) => {
        prev(connected);
        this.plugins.resetPollRevisions();
        if (connected) void this.plugins.pollPluginUiPanels();
      };
    }
    this.themeManager.onChange(() => {
      this.applyEffectiveCanvasTheme();
      this.bumpUi();
    });
    cleanups.push(
      onLocaleChange(() => {
        bumpSig(this.localeTick);
        this.bumpUi();
        this.notifyDocks("theme");
        this.queryCtrl.scheduler.invalidate("inspector");
        if (!this.minimalNonTimeline) void this.statusSync.refreshStatus();
      }),
    );

    const onMessage = (event: MessageEvent) => {
      updateHostImageCapabilities(event);
      const msg = event.data as { type?: string; target?: string; workspace?: string } | null;
      if (!msg || typeof msg !== "object") return;
      if (msg.type === "haltd:open-recording" && typeof msg.target === "string") {
        if (msg.workspace) this.state.workspace = msg.workspace;
        void this.openRecordingSource(msg.target);
      } else if (msg.type === "haltd:reload-series") {
        if (typeof msg.workspace === "string") this.syncWorkspaceParam(msg.workspace);
        void this.queryCtrl.loadSeries();
        void this.presetController.refreshFromServer(true);
      } else if (msg.type === "haltd:set-workspace" && typeof msg.workspace === "string") {
        if (this.syncWorkspaceParam(msg.workspace)) {
          void this.presetController.refreshFromServer();
          void this.refreshRecordingsList();
        }
      }
    };
    window.addEventListener("message", onMessage);
    cleanups.push(() => window.removeEventListener("message", onMessage));
    cleanups.push(this.seriesActions.wireShortcuts());

    const onVis = () => {
      if (!document.hidden) this.queryCtrl.scheduler.wake();
    };
    document.addEventListener("visibilitychange", onVis);
    cleanups.push(() => document.removeEventListener("visibilitychange", onVis));

    cleanups.push(connectOperator(this.client, statusMessage));
    this.client.connect();
    notifyHostBridgeReady();

    if (!this.minimalNonTimeline) {
      const timers = [
        window.setInterval(() => void this.statusSync.refreshStatus(), 1000),
        window.setInterval(() => {
          if (this.state.recording) bumpSig(this.recordTick);
        }, 500),
        window.setInterval(() => {
          pollRttSignals(this.client, this.state, this.bumpUi);
          void this.plugins.pollLiveDerivedOverlays();
        }, 1000),
        window.setInterval(() => void this.plugins.pollPluginUiPanels(), 5000),
      ];
      cleanups.push(() => {
        for (const id of timers) window.clearInterval(id);
      });
    }
    return () => {
      this.plugins.dispose();
      for (const fn of cleanups) fn();
    };
  }
}
