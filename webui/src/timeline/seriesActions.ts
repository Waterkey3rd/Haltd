/**
 * Headless signal, track, cursor, and canvas interaction actions.
 * Emits reactive UI notifications instead of mutating DOM directly.
 */

import type { Client, SeriesInfo } from "../client";
import type { ContextMenuActions, ContextMenuRequest } from "./contextMenu";
import type { InteractionCallbacks } from "./interactions";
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
import { stopFollowing } from "./toolbar";
import { applyTrackYScale, redrawTrackOverlaysOnly, repaintTracksAppearance } from "./tracks";

export interface SeriesActionsDeps {
  readonly client: Client;
  readonly state: TimelineState;
  readonly scheduler: RenderScheduler;
  loadSeries(): Promise<void>;
  requestRefresh(): void;
  rebuild(): void;
  onUiChange(): void;
  openExportPopover(): void;
  openContextMenu(req: ContextMenuRequest, actions: ContextMenuActions): void;
  onDragStateChange(active: boolean): void;
  onRangeSelected?(trackName: string): void;
}

export interface SeriesActions {
  zoomToRange(tA: number, tB: number): void;
  fitAllHistory(): void;
  clearCursors(): void;
  autoScaleTrackY(trackName: string): void;
  toggleAutoY(trackName: string): void;
  setManualYRange(trackName: string, min: number, max: number): void;
  toggleCollapse(trackName: string): void;
  selectSignal(item: SeriesInfo, trackName: string): void;
  selectTrack(trackName: string): void;
  applySeriesColor(item: SeriesInfo, color: string): Promise<void>;
  moveSeriesToTrack(seriesId: number, targetTrack: string | null): Promise<void>;
  plotRttSignalToTrack(signalName: string, targetTrack: string | null): Promise<void>;
  removeRttSeries(seriesId: number): void;
  toggleSignalHide(item: SeriesInfo): void;
  toggleSignalSolo(item: SeriesInfo): void;
  removeSignal(item: SeriesInfo): Promise<void>;
  pickColorForSignal(item: SeriesInfo): void;
  openSignalContextMenu(event: MouseEvent, trackName: string, signal: SeriesInfo): void;
  setDragging(active: boolean): void;
  readonly contextMenuActions: ContextMenuActions;
  readonly interactionCallbacks: InteractionCallbacks;
}

export function createSeriesActions(deps: SeriesActionsDeps): SeriesActions {
  const { client, state, scheduler } = deps;
  const invalidateCursors = () => scheduler.invalidate("readouts", "inspector", "overlays");

  const selectTrack = (trackName: string) => {
    state.selectedTrack = trackName;
    const track = state.tracks.find((tr) => tr.name === trackName);
    if (
      track &&
      (state.selectedSeriesId === null ||
        !track.members.some((m) => m.seriesId === state.selectedSeriesId))
    ) {
      state.selectedSeriesId = track.members[0]?.seriesId ?? null;
    }
    deps.onUiChange();
  };

  const selectSignal = (item: SeriesInfo, trackName: string) => {
    state.selectedSeriesId = item.seriesId;
    state.selectedTrack = trackName;
    deps.onUiChange();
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
    repaintTracksAppearance(state);
    deps.onUiChange();
  }

  function zoomToRange(tA: number, tB: number): void {
    const fitted = fitTimeRange(tA, tB);
    stopFollowing(state);
    state.division = fitted.division;
    state.viewEnd = fitted.viewEnd;
    deps.onUiChange();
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
    deps.onUiChange();
    if (state.lastColumns) scheduler.invalidate("waveforms");
    else deps.requestRefresh();
  }

  function toggleAutoY(trackName: string): void {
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
    deps.onUiChange();
    if (state.lastColumns || track.members.some((m) => state.streamBuffer.hasTrace(m.seriesId))) {
      scheduler.invalidate("waveforms");
    }
  }

  function setManualYRange(trackName: string, min: number, max: number): void {
    const track = state.tracks.find((tr) => tr.name === trackName);
    if (!track) return;
    Object.assign(getGroupYScale(state, trackName), { auto: false, min, max });
    applyTrackYScale(state, track);
    deps.onUiChange();
  }

  function toggleCollapse(trackName: string): void {
    const cfg = getGroupYScale(state, trackName);
    cfg.collapsed = !cfg.collapsed;
    deps.rebuild();
  }

  async function moveSeriesToTrack(seriesId: number, targetTrack: string | null): Promise<void> {
    const item = state.series.find((s) => s.seriesId === seriesId);
    if (!item) return;
    const nextGroup = targetTrack ?? nextCustomTrackName(state, item.name);
    item.group = nextGroup;
    if (state.splitLanes) state.splitLanes = false;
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

  function removeRttSeries(seriesId: number): void {
    void client
      .call("rtt.unplot", { seriesId })
      .then(() => deps.loadSeries())
      .catch((err) => statusMessage(String(err)));
  }

  function toggleSignalHide(item: SeriesInfo): void {
    state.soloSeriesId = null;
    if (state.hidden.has(item.seriesId)) state.hidden.delete(item.seriesId);
    else state.hidden.add(item.seriesId);
    repaintTracksAppearance(state);
    deps.onUiChange();
  }

  function toggleSignalSolo(item: SeriesInfo): void {
    state.soloSeriesId = state.soloSeriesId === item.seriesId ? null : item.seriesId;
    repaintTracksAppearance(state);
    deps.onUiChange();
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

  const openSignalContextMenu = (event: MouseEvent, trackName: string, signal: SeriesInfo) =>
    deps.openContextMenu(
      {
        clientX: event.clientX,
        clientY: event.clientY,
        trackName,
        timeAtCursor: state.hoverTime ?? state.sampleCursor,
        signal,
      },
      contextMenuActions,
    );

  const interactionCallbacks: InteractionCallbacks = {
    onSelectTrack: selectTrack,
    onStopFollowing: () => stopFollowing(state, deps.onUiChange),
    onRefresh: () => {
      deps.onUiChange();
      deps.requestRefresh();
    },
    onRedrawOverlays: () => scheduler.invalidate("overlays"),
    onHoverImmediate: () => redrawTrackOverlaysOnly(state),
    onUpdateReadouts: () => scheduler.invalidate("readouts"),
    onUpdateMeasure: () => scheduler.invalidate("inspector"),
    onApplyTrackY: (track: TrackRow) => {
      applyTrackYScale(state, track);
      deps.onUiChange();
    },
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
      selectTrack(trackName);
      if (instantZoom) zoomToRange(state.cursorA, state.cursorB);
      invalidateCursors();
      deps.onRangeSelected?.(trackName);
    },
    onPlaceSampleCursor: (time) => {
      state.sampleCursor = time;
      state.sampleCursorPinned = true;
      invalidateCursors();
    },
    onContextMenu: (req) => deps.openContextMenu(req, contextMenuActions),
  };

  return {
    zoomToRange,
    fitAllHistory,
    clearCursors,
    autoScaleTrackY,
    toggleAutoY,
    setManualYRange,
    toggleCollapse,
    selectSignal,
    selectTrack,
    applySeriesColor,
    moveSeriesToTrack,
    plotRttSignalToTrack,
    removeRttSeries,
    toggleSignalHide,
    toggleSignalSolo,
    removeSignal,
    pickColorForSignal,
    openSignalContextMenu,
    setDragging: deps.onDragStateChange,
    contextMenuActions,
    interactionCallbacks,
  };
}
