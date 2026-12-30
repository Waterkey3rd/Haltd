import type { Client, SeriesInfo } from "../client";
import { t } from "../i18n";
import { type ContextMenuActions, showContextMenu } from "./contextMenu";
import { byId } from "./dom";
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
  const invalidateCursors = () => scheduler.invalidate("readouts", "inspector", "overlays");

  const selectTrackSeries = (trackName: string) => {
    state.selectedTrack = trackName;
    const track = state.tracks.find((tr) => tr.name === trackName);
    if (
      track &&
      (state.selectedSeriesId === null ||
        !track.members.some((m) => m.seriesId === state.selectedSeriesId))
    ) {
      state.selectedSeriesId = track.members[0]?.seriesId ?? null;
    }
  };

  async function applySeriesColor(item: SeriesInfo, color: string): Promise<void> {
    item.color = color;
    try {
      if (isServerSeries(item)) {
        await client.call("timeline.update", {
          seriesId: item.seriesId,
          color,
          ...(item.group ? { group: item.group } : {}),
        });
      }
    } catch {
      // Ignore concurrent removal
    }
    syncTracksAppearance(state);
    deps.syncPresetDirty();
  }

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
    invalidateCursors();
  }

  function autoScaleTrackY(trackName: string): void {
    const track = state.tracks.find((tr) => tr.name === trackName);
    if (!track) return;
    getGroupYScale(state, trackName).auto = true;
    track.autoYCache = null;
    syncTrackYControls(state, track);
    if (state.lastColumns) scheduler.invalidate("waveforms");
    else deps.requestRefresh();
  }

  async function moveSeriesToTrack(seriesId: number, targetTrack: string | null): Promise<void> {
    const item = state.series.find((s) => s.seriesId === seriesId);
    if (!item) return;
    const nextGroup = targetTrack ?? nextCustomTrackName(state, item.name);
    item.group = nextGroup;
    if (state.splitLanes) {
      state.splitLanes = false;
      const btn = byId("layout-mode");
      if (btn) {
        btn.textContent = t("tl.layout.grouped");
        btn.setAttribute("aria-pressed", "false");
      }
    }
    state.selectedTrack = nextGroup;
    try {
      if (seriesId >= 0) {
        await client.call("timeline.update", {
          seriesId,
          group: nextGroup,
          ...(item.color ? { color: item.color } : {}),
        });
      }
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
    await client.call("rtt.plot", { rttSignal: signalName, group });
    state.selectedTrack = group;
    await deps.loadSeries();
  }

  function toggleSignalHide(item: SeriesInfo): void {
    state.soloSeriesId = null;
    if (state.hidden.has(item.seriesId)) state.hidden.delete(item.seriesId);
    else state.hidden.add(item.seriesId);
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
        state.derivedOverlay = {
          ...state.derivedOverlay,
          offlineSeriesIds: state.derivedOverlay.offlineSeriesIds.filter(
            (id) => id !== item.seriesId,
          ),
        };
      }
      state.streamBuffer.retainSeries(state.series.map((s) => s.seriesId));
      deps.rebuild();
      return deps.requestRefresh();
    }
    try {
      if (kind === "external" || kind === "live-derived") {
        await client.call("source.unregister", { seriesId: item.seriesId });
      } else if (item.actualMode === "rtt") {
        await client.call("rtt.unplot", { seriesId: item.seriesId });
      } else {
        await editDraft(
          client,
          state,
          draftSignals(state).filter((s) => s.expr !== item.name),
        );
      }
    } catch (error) {
      return statusMessage(String(error));
    }
    await deps.loadSeries();
  }

  function pickColorForSignal(item: SeriesInfo): void {
    const picker = Object.assign(document.createElement("input"), { type: "color" });
    Object.assign(picker.style, { position: "fixed", opacity: "0", pointerEvents: "none" });
    document.body.append(picker);
    picker.onchange = () => {
      void applySeriesColor(item, picker.value);
      picker.remove();
    };
    picker.onblur = () => picker.remove();
    picker.click();
  }

  const contextMenuActions: ContextMenuActions = {
    zoomToFit: fitAllHistory,
    autoScaleTrackY,
    placeCursorA: (time) => {
      state.cursorA = time;
      invalidateCursors();
    },
    placeCursorB: (time) => {
      state.cursorB = time;
      invalidateCursors();
    },
    placeSampleCursor: (time) => {
      state.sampleCursor = time;
      state.sampleCursorPinned = true;
      invalidateCursors();
    },
    addPin: (time) => {
      addPin(state, time);
      invalidateCursors();
    },
    removePin: (id) => {
      if (removePin(state, id)) invalidateCursors();
    },
    clearPins: () => {
      clearAllPins(state);
      invalidateCursors();
    },
    clearCursors,
    changeSignalColor: pickColorForSignal,
    moveSignalToTrack: (item, target) => void moveSeriesToTrack(item.seriesId, target),
    toggleHideSignal: toggleSignalHide,
    toggleSoloSignal: toggleSignalSolo,
    removeSignal: (item) => void removeSignal(item),
    exportVisibleCsv: () => deps.openExportPopover(),
  };

  const legendCallbacks: LegendCallbacks = {
    onSelectSignal: (item, trackName) => {
      state.selectedSeriesId = item.seriesId;
      state.selectedTrack = trackName;
      updateTrackSelectionHighlight(state);
    },
    onToggleVisible: toggleSignalHide,
    onChangeColor: (item, color) => void applySeriesColor(item, color),
    onToggleSolo: toggleSignalSolo,
    onRemoveSignal: (item) => void removeSignal(item),
    onToggleAutoY: (trackName) => {
      const track = state.tracks.find((tr) => tr.name === trackName);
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
      const track = state.tracks.find((tr) => tr.name === trackName);
      if (!track) return;
      Object.assign(getGroupYScale(state, trackName), { auto: false, min, max });
      applyTrackYScale(state, track);
      deps.syncPresetDirty();
    },
    onToggleCollapse: (trackName) => {
      const cfg = getGroupYScale(state, trackName);
      cfg.collapsed = !cfg.collapsed;
      deps.rebuild();
    },
    onMoveSeriesToTrack: (id, target) => void moveSeriesToTrack(id, target),
    onPlotRttSignal: (sig, target) => void plotRttSignalToTrack(sig, target),
    onRemoveRttSeries: (seriesId) => {
      void client
        .call("rtt.unplot", { seriesId })
        .then(() => deps.loadSeries())
        .catch((err) => statusMessage(String(err)));
    },
    onContextMenuSignal: (event, trackName, signal) =>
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
      ),
    onDragStateChange: (active) => byId("new-track-drop")?.classList.toggle("is-active", active),
  };

  const interactionCallbacks: InteractionCallbacks = {
    onSelectTrack: (trackName) => {
      selectTrackSeries(trackName);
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
    onZoomToRange: zoomToRange,
    onSelectRange: (t0, t1, trackName, instantZoom) => {
      state.cursorA = Math.min(t0, t1);
      state.cursorB = Math.max(t0, t1);
      selectTrackSeries(trackName);
      if (instantZoom) zoomToRange(state.cursorA, state.cursorB);
      invalidateCursors();
      deps.onRangeSelected?.(trackName);
    },
    onPlaceSampleCursor: (time) => {
      state.sampleCursor = time;
      state.sampleCursorPinned = true;
      invalidateCursors();
    },
    onContextMenu: (req) => showContextMenu(state, req, contextMenuActions),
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
