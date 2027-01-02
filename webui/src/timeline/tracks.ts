/**
 * High-performance Canvas2D frame, query, overlay, and layout renderer for
 * Timeline tracks. Declarative track/legend DOM is owned by `ui/TrackWorkspace.tsx`.
 */

import type { QueryResult, SeriesInfo } from "../client";
import type { TimeSeriesLayer } from "./canvasPlot";
import { updateCursorInspector } from "./cursorInspector";
import { drawSharedAxis, drawTrackOverlay, invalidateAxisSizeCache } from "./cursors";
import { updateLegendReadouts } from "./legend";
import { MARKERS_AT_DIVISION, spanSeconds } from "./math";
import { drawOverview, invalidateOverviewSizeCache } from "./overview";
import {
  colorOf,
  getGroupYScale,
  isSeriesVisible,
  NS,
  syncHoverTimeFromRelX,
  type TimelineState,
  type TrackRow,
} from "./state";

interface TracksDomRefs {
  getTracksScroll: () => HTMLElement | null;
  getSharedAxisCanvas: () => HTMLCanvasElement | null;
}

let domRefs: TracksDomRefs = {
  getTracksScroll: () =>
    typeof document !== "undefined" ? document.getElementById("tracks-scroll") : null,
  getSharedAxisCanvas: () =>
    typeof document !== "undefined"
      ? (document.getElementById("shared-axis-canvas") as HTMLCanvasElement | null)
      : null,
};

export function bindTracksDomRefs(refs: TracksDomRefs): void {
  domRefs = refs;
}

export const measureCanvasWrapWidth = (wrap: HTMLElement): number =>
  Math.max(120, Math.floor(wrap.getBoundingClientRect().width) || wrap.clientWidth || 600);

export function isHalted(state: TimelineState, seconds: number): boolean {
  for (let i = state.halts.length - 1; i >= 0; i--) {
    const halt = state.halts[i];
    if (seconds >= halt.from && seconds <= (halt.to ?? Infinity)) return true;
    if (halt.to !== null && halt.to < seconds) return false;
  }
  return false;
}

export function hasHaltsInRange(state: TimelineState, start: number, end: number): boolean {
  for (let i = state.halts.length - 1; i >= 0; i--) {
    const halt = state.halts[i];
    if ((halt.to ?? Infinity) < start) break;
    if (halt.from <= end) return true;
  }
  return false;
}

export function applyTrackYScale(state: TimelineState, track: TrackRow): void {
  const cfg = getGroupYScale(state, track.name);
  if (!cfg.auto && cfg.max > cfg.min) track.plot.setYScale(cfg.min, cfg.max);
}

const activeMemberIds = (state: TimelineState) =>
  state.tracks.flatMap((tr) =>
    tr.members.filter((m) => m.actualMode !== "none").map((m) => m.seriesId),
  );

export function repaintTracksAppearance(state: TimelineState): void {
  const t0 = state.viewEnd - spanSeconds(state.division);
  if (
    state.tracks.length > 0 &&
    state.streamBuffer.canServe(activeMemberIds(state), t0, state.historyStart)
  ) {
    drawStreamFrame(state);
    return;
  }
  if (state.lastColumns) {
    applyCachedWaveforms(state);
    return;
  }
  for (const track of state.tracks) {
    if (!getGroupYScale(state, track.name).collapsed) track.plot.repaint();
  }
  updateLegendReadouts(state);
  updateCursorInspector(state);
}

export function redrawTrackOverlaysOnly(state: TimelineState): void {
  for (const track of state.tracks) {
    if (!getGroupYScale(state, track.name).collapsed) drawTrackOverlay(state, track);
  }
}

export function redrawAllOverlays(state: TimelineState): void {
  redrawTrackOverlaysOnly(state);
  const axisCanvas = domRefs.getSharedAxisCanvas();
  if (axisCanvas) drawSharedAxis(axisCanvas, state);
  drawOverview(state);
}

function computeTrackViewportHeights(state: TimelineState): void {
  const scrollH = domRefs.getTracksScroll()?.clientHeight ?? 0;
  const expanded: TrackRow[] = [];
  let fixedChrome = 0;
  for (const track of state.tracks) {
    if (getGroupYScale(state, track.name).collapsed) {
      fixedChrome += track.element.offsetHeight || 34;
    } else {
      expanded.push(track);
      fixedChrome += 6;
    }
  }
  if (expanded.length === 0) return;
  const availH = Math.max(0, scrollH - fixedChrome);
  const nominalSum = expanded.reduce((sum, tr) => sum + tr.heightPx, 0);
  if (availH <= nominalSum || nominalSum <= 0) {
    for (const track of expanded) track.renderedHeightPx = track.heightPx;
    return;
  }
  let assigned = 0;
  for (let i = 0; i < expanded.length; i++) {
    const track = expanded[i];
    if (i === expanded.length - 1) {
      track.renderedHeightPx = Math.max(track.heightPx, availH - assigned);
    } else {
      const h = Math.max(track.heightPx, Math.floor((availH * track.heightPx) / nominalSum));
      track.renderedHeightPx = h;
      assigned += h;
    }
  }
}

export function resizeAllTracks(state: TimelineState): void {
  invalidateAxisSizeCache();
  invalidateOverviewSizeCache();
  computeTrackViewportHeights(state);
  for (const track of state.tracks) {
    if (getGroupYScale(state, track.name).collapsed) continue;
    const width = measureCanvasWrapWidth(track.canvasWrap);
    const height = track.renderedHeightPx;
    if (track.plot.width !== width || track.plot.height !== height) {
      track.plot.setSize({ width, height });
    } else {
      drawTrackOverlay(state, track);
    }
    track.overRect = null;
  }
  const axisCanvas = domRefs.getSharedAxisCanvas();
  if (axisCanvas) drawSharedAxis(axisCanvas, state);
  drawOverview(state);
}

export function applyCachedWaveforms(state: TimelineState): void {
  if (state.lastColumns) drawQueryResult(state, state.lastColumns.result);
}

function renderTrackLayers(
  state: TimelineState,
  track: TrackRow,
  xMin: number,
  xMax: number,
  layers: readonly TimeSeriesLayer[],
): void {
  const yCfg = getGroupYScale(state, track.name);
  const res = track.plot.renderTimeDomain({
    xMin,
    xMax,
    division: state.division,
    yAuto: yCfg.auto,
    yMin: yCfg.min,
    yMax: yCfg.max,
    autoYCache: track.autoYCache,
    theme: state.canvasTheme,
    halts: state.halts,
    showBands: state.showBands,
    bandAlphaHex: state.canvasTheme.isLight ? "24" : "33",
    series: layers,
  });
  track.renderedViewEpoch = state.viewEpoch;
  track.autoYCache = res.autoYCache;
  if (yCfg.auto) {
    yCfg.min = res.yMin;
    yCfg.max = res.yMax;
  }
}

function finishFrameSync(state: TimelineState, xMin: number, xMax: number): void {
  syncHoverTimeFromRelX(state);
  const axisCanvas = domRefs.getSharedAxisCanvas();
  if (axisCanvas) drawSharedAxis(axisCanvas, state);
  drawOverview(state);
  const scroll = domRefs.getTracksScroll();
  if (scroll) {
    const tag = `${Math.round(xMin * NS)},${Math.round(xMax * NS)}`;
    if (scroll.dataset.range !== tag) scroll.dataset.range = tag;
  }
  updateLegendReadouts(state);
  updateCursorInspector(state);
}

function appendWindow(
  layers: TimeSeriesLayer[],
  state: TimelineState,
  member: SeriesInfo,
  start: number,
  end: number,
  showPoints: boolean,
  slot = 0,
): void {
  const win = state.streamBuffer.getWindow(member.seriesId, start, end, slot);
  if (!win || win.end <= win.start) return;
  layers.push({
    kind: "raw",
    ts: win.ts,
    vs: win.vs,
    start: win.start,
    end: win.end,
    color: colorOf(state, member),
    showPoints,
  });
}

export function drawStreamFrame(state: TimelineState): void {
  const tEnd = state.viewEnd;
  const tStart = tEnd - spanSeconds(state.division);
  const showPoints = state.division <= MARKERS_AT_DIVISION;
  for (const track of state.tracks) {
    if (getGroupYScale(state, track.name).collapsed) continue;
    const layers: TimeSeriesLayer[] = [];
    for (let i = 0; i < track.members.length; i++) {
      if (isSeriesVisible(state, track.members[i])) {
        appendWindow(layers, state, track.members[i], tStart, tEnd, showPoints, i);
      }
    }
    renderTrackLayers(state, track, tStart, tEnd, layers);
  }
  finishFrameSync(state, tStart, tEnd);
}

export function drawQueryResult(
  state: TimelineState,
  result: QueryResult,
  queriedIds?: readonly number[],
  viewRangeOverride?: { startSec: number; endSec: number },
): void {
  if (result.unchanged) return;
  state.lastRevision = result.revision;

  const start = result.t0 / NS;
  const end = result.t1 / NS;
  const xMin = viewRangeOverride ? viewRangeOverride.startSec : start;
  const xMax = viewRangeOverride ? viewRangeOverride.endSec : end;
  if (start > 0 && (state.historyStart === 0 || start < state.historyStart)) {
    state.historyStart = start;
  }

  const isRaw = Boolean(result.raw && result.rawXs);
  let xs: Float64Array;
  if (isRaw && result.rawXs) {
    xs = result.rawXs;
    state.lastColumns = { result, xs };
    state.streamBuffer.seedFromRawResult(result, queriedIds);
  } else {
    state.streamBuffer.markSeeded(true);
    const cols = result.columns;
    const step = cols > 0 ? (result.t1 - result.t0) / cols / NS : 0;
    if (state.scratchXs.length !== cols) state.scratchXs = new Float64Array(cols);
    xs = state.scratchXs;
    for (let i = 0; i < cols; i++) xs[i] = start + (i + 0.5) * step;
    state.lastColumns = { result, xs };
  }

  const showPoints = state.division <= MARKERS_AT_DIVISION;
  for (const track of state.tracks) {
    if (getGroupYScale(state, track.name).collapsed) continue;
    const layers: TimeSeriesLayer[] = [];
    for (const member of track.members) {
      if (!isSeriesVisible(state, member)) continue;
      if (state.streamBuffer.hasTrace(member.seriesId)) {
        appendWindow(layers, state, member, xMin, xMax, showPoints);
        continue;
      }
      const data = result.series.get(member.seriesId);
      if (!data) continue;
      const color = colorOf(state, member);
      if (isRaw) {
        if (data.max.length === xs.length && xs.length > 0) {
          layers.push({
            kind: "raw",
            ts: xs,
            vs: data.max,
            start: 0,
            end: xs.length,
            color,
            showPoints,
          });
        }
      } else if (result.columns > 0) {
        layers.push({ kind: "lod", xs, min: data.min, max: data.max, color });
      }
    }
    renderTrackLayers(state, track, xMin, xMax, layers);
  }
  finishFrameSync(state, xMin, xMax);
}

/** Paint whatever data is currently cached/buffered onto mounted track canvases. */
export function syncMountedTracksFrame(state: TimelineState): void {
  resizeAllTracks(state);
  const ids = activeMemberIds(state);
  const t0 = state.viewEnd - spanSeconds(state.division);
  if (ids.length > 0 && state.streamBuffer.canServe(ids, t0, state.historyStart)) {
    drawStreamFrame(state);
  } else if (state.lastColumns) {
    drawQueryResult(state, state.lastColumns.result);
  } else {
    updateLegendReadouts(state);
    updateCursorInspector(state);
    const axisCanvas = domRefs.getSharedAxisCanvas();
    if (axisCanvas) drawSharedAxis(axisCanvas, state);
  }
}
