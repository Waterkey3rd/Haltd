import type { Client, SeriesInfo } from "../client";
import { t } from "../i18n";
import { type ContextMenuActions, showContextMenu } from "./contextMenu";
import type { InteractionCallbacks } from "./interactions";
import type { LegendCallbacks } from "./legend";
import { FOLLOW_LAG_S, fitTimeRange } from "./math";
import { draftSignals, editDraft, statusMessage } from "./planDraft";
import type { RenderScheduler } from "./scheduler";
import { isServerSeries, seriesKind } from "./seriesSource";
import {
  addPin,
  clearAllPins,
  getGroupYScale,
  nextCustomTrackName,
  nowSeconds,
  removePin,
  setSeriesList,
  type TimelineState,
  type TrackRow,
} from "./state";
import { stopFollowing, syncDivisionControls } from "./toolbar";
import {
  applyTrackYScale,
  redrawTrackOverlaysOnly,
  syncTracksAppearance,
  syncTrackYControls,
  updateTrackSelectionHighlight,
} from "./tracks";

export interface SeriesActionsDeps {
  readonly client: Client;
  readonly state: TimelineState;
  readonly scheduler: RenderScheduler;
  loadSeries(): Promise<void>;
  requestRefresh(): void;
  rebuild(): void;
  openExportPopover(): void;
  syncPresetDirty(): void;
  onRangeSelected?(trackName: string): void;
}

export interface SeriesActions {
  zoomToRange(tA: number, tB: number): void;
  fitAllHistory(): void;
  clearCursors(): void;
  autoScaleTrackY(trackName: string): void;
  moveSeriesToTrack(seriesId: number, targetTrack: string | null): Promise<void>;
  plotRttSignalToTrack(signalName: string, targetTrack: string | null): Promise<void>;
  toggleSignalHide(item: SeriesInfo): void;
  toggleSignalSolo(item: SeriesInfo): void;
  removeSignal(item: SeriesInfo): Promise<void>;
  pickColorForSignal(item: SeriesInfo): void;
  readonly contextMenuActions: ContextMenuActions;
  readonly legendCallbacks: LegendCallbacks;
  readonly interactionCallbacks: InteractionCallbacks;
}

export function createSeriesActions(deps: SeriesActionsDeps): SeriesActions {
  const { client, state, scheduler } = deps;

  function zoomToRange(tA: number, tB: number): void {
    const fitted = fitTimeRange(tA, tB);
    stopFollowing(state);
    state.division = fitted.division;
    state.viewEnd = fitted.viewEnd;
    syncDivisionControls(state);
    deps.requestRefresh();
  }

  function fitAllHistory(): void {
    if (state.offlineView) {
      zoomToRange(0, Math.max(0.01, state.offlineView.durationSec));
      return;
    }
    const now = Math.max(nowSeconds(state) - FOLLOW_LAG_S, state.viewEnd, 0.5);
    const lo = Math.max(0, state.historyStart);
    zoomToRange(lo, Math.max(lo + 0.01, now));
  }

  function clearCursors(): void {
    state.cursorA = null;
    state.cursorB = null;
    state.sampleCursor = null;
    state.sampleCursorPinned = false;
    scheduler.invalidate("readouts", "inspector", "overlays");
  }

  function autoScaleTrackY(trackName: string): void {
    const track = state.tracks.find((t) => t.name === trackName);
    if (!track) return;
    const cfg = getGroupYScale(state, trackName);
    cfg.auto = true;
    track.autoYCache = null;
    syncTrackYControls(state, track);
    if (state.lastColumns) {
      scheduler.invalidate("waveforms");
    } else {
      deps.requestRefresh();
    }
  }

  async function moveSeriesToTrack(seriesId: number, targetTrack: string | null): Promise<void> {
    const item = state.series.find((s) => s.seriesId === seriesId);
    if (!item) return;
    const nextGroup = targetTrack ?? nextCustomTrackName(state, item.name);
    item.group = nextGroup;
    if (state.splitLanes) {
      state.splitLanes = false;
      const btn = document.getElementById("layout-mode");
      if (btn) {
        btn.textContent = t("tl.layout.grouped");
        btn.setAttribute("aria-pressed", "false");
      }
    }
    state.selectedTrack = nextGroup;
    try {
      if (seriesId >= 0)
        await client.call("timeline.update", {
          seriesId,
          group: nextGroup,
          ...(item.color ? { color: item.color } : {}),
        });
    } catch {
      // Keep local group fallback if series was removed concurrently
    }
    deps.rebuild();
  }

  async function plotRttSignalToTrack(
    signalName: string,
    targetTrack: string | null,
  ): Promise<void> {
    const group = targetTrack ?? nextCustomTrackName(state, `rtt:${signalName}`);
    await client.call("rtt.plot", {
      rttSignal: signalName,
      group,
    });
    state.selectedTrack = group;
    await deps.loadSeries();
  }

  function toggleSignalHide(item: SeriesInfo): void {
    state.soloSeriesId = null;
    if (state.hidden.has(item.seriesId)) {
      state.hidden.delete(item.seriesId);
    } else {
      state.hidden.add(item.seriesId);
    }
    syncTracksAppearance(state);
    deps.syncPresetDirty();
  }

  function toggleSignalSolo(item: SeriesInfo): void {
    state.soloSeriesId = state.soloSeriesId === item.seriesId ? null : item.seriesId;
    syncTracksAppearance(state);
    deps.syncPresetDirty();
  }

  async function removeSignal(item: SeriesInfo): Promise<void> {
    if (state.soloSeriesId === item.seriesId) state.soloSeriesId = null;
    if (state.selectedSeriesId === item.seriesId) state.selectedSeriesId = null;
    const kind = seriesKind(item);
    if (kind === "offline-derived") {
      setSeriesList(
        state,
        state.series.filter((s) => s.seriesId !== item.seriesId),
      );
      if (state.derivedOverlay) {
        const remaining = state.derivedOverlay.offlineSeriesIds.filter(
          (id) => id !== item.seriesId,
        );
        state.derivedOverlay = { ...state.derivedOverlay, offlineSeriesIds: remaining };
      }
      state.streamBuffer.retainSeries(state.series.map((s) => s.seriesId));
      deps.rebuild();
      deps.requestRefresh();
      return;
    }
    if (kind === "external" || kind === "live-derived") {
      try {
        await client.call("source.unregister", { seriesId: item.seriesId });
      } catch (error) {
        return statusMessage(String(error));
      }
      await deps.loadSeries();
      return;
    }
    if (item.actualMode === "rtt") {
      await client.call("rtt.unplot", { seriesId: item.seriesId });
    } else {
      try {
        await editDraft(
          client,
          state,
          draftSignals(state).filter((s) => s.expr !== item.name),
        );
      } catch (error) {
        return statusMessage(String(error));
      }
    }
    await deps.loadSeries();
  }

  function pickColorForSignal(item: SeriesInfo): void {
    const picker = document.createElement("input");
    picker.type = "color";
    picker.style.position = "fixed";
    picker.style.opacity = "0";
    picker.style.pointerEvents = "none";
    document.body.append(picker);
    picker.onchange = async () => {
      item.color = picker.value;
      try {
        if (isServerSeries(item))
          await client.call("timeline.update", {
            seriesId: item.seriesId,
            color: picker.value,
            ...(item.group ? { group: item.group } : {}),
          });
      } catch {
        // Ignore
      }
      picker.remove();
      syncTracksAppearance(state);
      deps.syncPresetDirty();
    };
    picker.onblur = () => picker.remove();
    picker.click();
  }

  const contextMenuActions: ContextMenuActions = {
    zoomToFit: () => fitAllHistory(),
    autoScaleTrackY: (trackName) => autoScaleTrackY(trackName),
    placeCursorA: (time) => {
      state.cursorA = time;
      scheduler.invalidate("readouts", "inspector", "overlays");
    },
    placeCursorB: (time) => {
      state.cursorB = time;
      scheduler.invalidate("readouts", "inspector", "overlays");
    },
    placeSampleCursor: (time) => {
      state.sampleCursor = time;
      state.sampleCursorPinned = true;
      scheduler.invalidate("readouts", "inspector", "overlays");
    },
    addPin: (time) => {
      addPin(state, time);
      scheduler.invalidate("readouts", "inspector", "overlays");
    },
    removePin: (id) => {
      if (removePin(state, id)) {
        scheduler.invalidate("readouts", "inspector", "overlays");
      }
    },
    clearPins: () => {
      clearAllPins(state);
      scheduler.invalidate("readouts", "inspector", "overlays");
    },
    clearCursors: () => clearCursors(),
    changeSignalColor: (item) => pickColorForSignal(item),
    moveSignalToTrack: (item, targetTrack) => void moveSeriesToTrack(item.seriesId, targetTrack),
    toggleHideSignal: (item) => toggleSignalHide(item),
    toggleSoloSignal: (item) => toggleSignalSolo(item),
    removeSignal: (item) => void removeSignal(item),
    exportVisibleCsv: () => deps.openExportPopover(),
  };

  const legendCallbacks: LegendCallbacks = {
    onSelectSignal: (item, trackName) => {
      state.selectedSeriesId = item.seriesId;
      state.selectedTrack = trackName;
      updateTrackSelectionHighlight(state);
    },
    onToggleVisible: (item) => toggleSignalHide(item),
    onChangeColor: async (item, color) => {
      item.color = color;
      try {
        if (isServerSeries(item))
          await client.call("timeline.update", {
            seriesId: item.seriesId,
            color,
            ...(item.group ? { group: item.group } : {}),
          });
      } catch {
        // Ignore
      }
      syncTracksAppearance(state);
      deps.syncPresetDirty();
    },
    onToggleSolo: (item) => toggleSignalSolo(item),
    onRemoveSignal: (item) => void removeSignal(item),
    onToggleAutoY: (trackName) => {
      const track = state.tracks.find((t) => t.name === trackName);
      if (!track) return;
      const cfg = getGroupYScale(state, trackName);
      if (cfg.auto) {
        cfg.auto = false;
        cfg.min = track.plot.scales.y.min ?? -1;
        cfg.max = track.plot.scales.y.max ?? 1;
      } else {
        cfg.auto = true;
        track.autoYCache = null;
      }
      syncTrackYControls(state, track);
      if (state.lastColumns || track.members.some((m) => state.streamBuffer.hasTrace(m.seriesId))) {
        scheduler.invalidate("waveforms");
      }
      deps.syncPresetDirty();
    },
    onManualYRange: (trackName, min, max) => {
      const track = state.tracks.find((t) => t.name === trackName);
      if (!track) return;
      const cfg = getGroupYScale(state, trackName);
      cfg.auto = false;
      cfg.min = min;
      cfg.max = max;
      applyTrackYScale(state, track);
      deps.syncPresetDirty();
    },
    onToggleCollapse: (trackName) => {
      const cfg = getGroupYScale(state, trackName);
      cfg.collapsed = !cfg.collapsed;
      deps.rebuild();
    },
    onMoveSeriesToTrack: (seriesId, targetTrack) => void moveSeriesToTrack(seriesId, targetTrack),
    onPlotRttSignal: (signalName, targetTrack) =>
      void plotRttSignalToTrack(signalName, targetTrack),
    onRemoveRttSeries: (seriesId) => {
      void client
        .call("rtt.unplot", { seriesId })
        .then(() => deps.loadSeries())
        .catch((err) => statusMessage(String(err)));
    },
    onContextMenuSignal: (event, trackName, signal) => {
      showContextMenu(
        state,
        {
          clientX: event.clientX,
          clientY: event.clientY,
          trackName,
          timeAtCursor: state.hoverTime ?? state.sampleCursor,
          signal,
        },
        contextMenuActions,
      );
    },
    onDragStateChange: (active) => {
      const dropZone = document.getElementById("new-track-drop");
      if (dropZone) dropZone.classList.toggle("is-active", active);
    },
  };

  const interactionCallbacks: InteractionCallbacks = {
    onSelectTrack: (trackName: string) => {
      state.selectedTrack = trackName;
      const track = state.tracks.find((t) => t.name === trackName);
      if (
        track &&
        (state.selectedSeriesId === null ||
          !track.members.some((m) => m.seriesId === state.selectedSeriesId))
      ) {
        state.selectedSeriesId = track.members[0]?.seriesId ?? null;
      }
      updateTrackSelectionHighlight(state);
    },
    onStopFollowing: () => stopFollowing(state),
    onRefresh: () => {
      syncDivisionControls(state);
      deps.requestRefresh();
    },
    onRedrawOverlays: () => scheduler.invalidate("overlays"),
    onHoverImmediate: () => redrawTrackOverlaysOnly(state),
    onUpdateReadouts: () => scheduler.invalidate("readouts"),
    onUpdateMeasure: () => scheduler.invalidate("inspector"),
    onApplyTrackY: (track: TrackRow) => applyTrackYScale(state, track),
    onFocusSpan: (start, end) => {
      state.cursorA = start;
      state.cursorB = end;
      const pad = Math.max(0.002, (end - start) * 0.2);
      zoomToRange(start - pad, end + pad);
      scheduler.invalidate("inspector", "overlays");
    },
    onZoomToRange: (t0: number, t1: number) => zoomToRange(t0, t1),
    onSelectRange: (t0: number, t1: number, trackName: string, instantZoom: boolean) => {
      const lo = Math.min(t0, t1);
      const hi = Math.max(t0, t1);
      state.cursorA = lo;
      state.cursorB = hi;
      state.selectedTrack = trackName;
      const track = state.tracks.find((tr) => tr.name === trackName);
      if (
        track &&
        (state.selectedSeriesId === null ||
          !track.members.some((m) => m.seriesId === state.selectedSeriesId))
      ) {
        state.selectedSeriesId = track.members[0]?.seriesId ?? null;
      }
      if (instantZoom) {
        zoomToRange(lo, hi);
      }
      scheduler.invalidate("readouts", "inspector", "overlays");
      deps.onRangeSelected?.(trackName);
    },
    onPlaceSampleCursor: (time: number) => {
      state.sampleCursor = time;
      state.sampleCursorPinned = true;
      scheduler.invalidate("readouts", "inspector", "overlays");
    },
    onContextMenu: (req) => {
      showContextMenu(state, req, contextMenuActions);
    },
  };

  return {
    zoomToRange,
    fitAllHistory,
    clearCursors,
    autoScaleTrackY,
    moveSeriesToTrack,
    plotRttSignalToTrack,
    toggleSignalHide,
    toggleSignalSolo,
    removeSignal,
    pickColorForSignal,
    contextMenuActions,
    legendCallbacks,
    interactionCallbacks,
  };
}
