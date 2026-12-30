import type { QueryResult, SeriesInfo } from "../client";
import { t } from "../i18n";
import { CanvasPlot, type TimeSeriesLayer } from "./canvasPlot";
import { updateCursorInspector } from "./cursorInspector";
import { drawSharedAxis, drawTrackOverlay, invalidateAxisSizeCache } from "./cursors";
import { byId, el } from "./dom";
import { attachTrackInteractions, type InteractionCallbacks } from "./interactions";
import {
  type LegendCallbacks,
  renderTrackLegendHeader,
  renderTrackLegendSignals,
  uniformTrackBadge,
  updateLegendReadouts,
} from "./legend";
import { formatNumber, MARKERS_AT_DIVISION, spanSeconds } from "./math";
import { drawOverview, invalidateOverviewSizeCache } from "./overview";
import {
  colorOf,
  DEFAULT_TRACK_HEIGHT,
  effectiveGroupOf,
  getGroupYScale,
  isSeriesVisible,
  MAX_TRACK_HEIGHT,
  MIN_TRACK_HEIGHT,
  NS,
  saveTrackHeights,
  syncHoverTimeFromRelX,
  type TimelineState,
  type TrackRow,
  toHexColor,
  Y_AXIS_SIZE,
} from "./state";

let trackAbortControllers: AbortController[] = [];
let cachedTracksScroll: HTMLElement | null = null;
let cachedSharedAxisCanvas: HTMLCanvasElement | null = null;
let scrollSyncState: TimelineState | null = null;
let scrollListenerAttached = false;
let trackWrapObserver: ResizeObserver | null = null;
let trackLayoutCallback: (() => void) | null = null;

export function bindTrackLayoutObserver(onLayoutChanged: () => void): void {
  trackLayoutCallback = onLayoutChanged;
}

const measureCanvasWrapWidth = (wrap: HTMLElement) =>
  Math.max(120, Math.floor(wrap.getBoundingClientRect().width) || wrap.clientWidth || 600);

const getTracksScroll = () => (cachedTracksScroll ??= byId("tracks-scroll"));
const getSharedAxisCanvas = () =>
  (cachedSharedAxisCanvas ??= byId<HTMLCanvasElement>("shared-axis-canvas"));

function ensureScrollRectSync(state: TimelineState): void {
  scrollSyncState = state;
  if (scrollListenerAttached) return;
  const scroll = getTracksScroll();
  if (!scroll) return;
  scrollListenerAttached = true;
  scroll.addEventListener(
    "scroll",
    () => {
      if (!scrollSyncState) return;
      for (const track of scrollSyncState.tracks) track.overRect = null;
    },
    { passive: true },
  );
}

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

export function destroyTracks(state: TimelineState): void {
  for (const ac of trackAbortControllers) ac.abort();
  trackAbortControllers = [];
  for (const track of state.tracks) {
    track.plot.destroy();
    track.element.remove();
  }
  state.tracks = [];
}

export function syncTrackYControls(state: TimelineState, track: TrackRow): void {
  const cfg = getGroupYScale(state, track.name);
  track.yAutoBtn.textContent = t(cfg.auto ? "tl.track.autoY" : "tl.track.lockY");
  track.yAutoBtn.setAttribute("aria-pressed", String(!cfg.auto));
  track.yRangeWrap.hidden = cfg.auto;
  if (!cfg.auto) {
    if (document.activeElement !== track.yMinInput)
      track.yMinInput.value = formatNumber(cfg.min, 4);
    if (document.activeElement !== track.yMaxInput)
      track.yMaxInput.value = formatNumber(cfg.max, 4);
  }
}

export function applyTrackYScale(state: TimelineState, track: TrackRow): void {
  const cfg = getGroupYScale(state, track.name);
  syncTrackYControls(state, track);
  if (!cfg.auto && cfg.max > cfg.min) track.plot.setYScale(cfg.min, cfg.max);
}

export function updateTrackSelectionHighlight(state: TimelineState): void {
  for (const track of state.tracks) {
    track.element.classList.toggle("is-selected", state.selectedTrack === track.name);
    for (const [id, card] of track.legendCards) {
      card.classList.toggle("is-selected", state.selectedSeriesId === id);
    }
  }
}

export function applySeriesFilter(state: TimelineState): void {
  const filter = state.seriesFilter.trim().toLowerCase();
  for (const track of state.tracks) {
    for (const item of track.members) {
      const dom = track.legendSignals.get(item.seriesId);
      if (!dom) continue;
      const out =
        Boolean(filter) &&
        !`${item.name} ${item.root} ${item.group ?? ""} ${item.actualMode}`
          .toLowerCase()
          .includes(filter);
      dom.row.classList.toggle("is-filtered-out", out);
    }
  }
}

const activeMemberIds = (state: TimelineState) =>
  state.tracks.flatMap((tr) =>
    tr.members.filter((m) => m.actualMode !== "none").map((m) => m.seriesId),
  );

export function syncTracksAppearance(state: TimelineState): void {
  for (const track of state.tracks) {
    for (const item of track.members) {
      const dom = track.legendSignals.get(item.seriesId);
      if (!dom) continue;
      const visible = isSeriesVisible(state, item);
      const color = colorOf(state, item);
      dom.row.classList.toggle("is-hidden", !visible);
      dom.checkbox.checked = visible;
      dom.checkbox.style.accentColor = color;
      dom.swatch.value = toHexColor(color);
      dom.soloBtn.classList.toggle("active", state.soloSeriesId === item.seriesId);
    }
  }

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
  const axisCanvas = getSharedAxisCanvas();
  if (axisCanvas) drawSharedAxis(axisCanvas, state);
  drawOverview(state);
}

function computeTrackViewportHeights(state: TimelineState): void {
  const scrollH = getTracksScroll()?.clientHeight ?? 0;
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
  const axisCanvas = getSharedAxisCanvas();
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
  track.autoYCache = res.autoYCache;
  if (yCfg.auto) {
    yCfg.min = res.yMin;
    yCfg.max = res.yMax;
  }
}

function finishFrameSync(state: TimelineState, xMin: number, xMax: number): void {
  syncHoverTimeFromRelX(state);
  const axisCanvas = getSharedAxisCanvas();
  if (axisCanvas) drawSharedAxis(axisCanvas, state);
  drawOverview(state);
  const scroll = getTracksScroll();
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

export function rebuildTracks(
  state: TimelineState,
  legendCallbacks: LegendCallbacks,
  interactionCallbacks: InteractionCallbacks,
): void {
  ensureScrollRectSync(state);
  destroyTracks(state);

  if (state.soloSeriesId !== null && !state.series.some((s) => s.seriesId === state.soloSeriesId)) {
    state.soloSeriesId = null;
  }
  if (
    state.selectedSeriesId !== null &&
    !state.series.some((s) => s.seriesId === state.selectedSeriesId)
  ) {
    state.selectedSeriesId = state.series[0]?.seriesId ?? null;
  }

  const trackNames = [...new Set(state.series.map((item) => effectiveGroupOf(state, item)))];
  if (state.selectedTrack === null || !trackNames.includes(state.selectedTrack)) {
    state.selectedTrack = trackNames[0] ?? null;
  }

  const emptyEl = byId("empty");
  const tracksList = byId("tracks-list");
  const sharedAxisBar = byId("shared-axis-bar");
  const sharedAxisCanvas = byId("shared-axis-canvas");
  if (emptyEl) emptyEl.hidden = state.series.length > 0;
  if (tracksList) tracksList.hidden = trackNames.length === 0;
  if (sharedAxisBar) sharedAxisBar.hidden = false;
  if (sharedAxisCanvas) sharedAxisCanvas.hidden = trackNames.length === 0;
  if (!tracksList) return;

  const seriesCountEl = byId("series-count");
  if (seriesCountEl) seriesCountEl.textContent = String(state.series.length);

  trackWrapObserver?.disconnect();
  trackWrapObserver =
    typeof ResizeObserver !== "undefined" && trackLayoutCallback
      ? new ResizeObserver(() => trackLayoutCallback?.())
      : null;

  for (const name of trackNames) {
    const members = state.series.filter((item) => effectiveGroupOf(state, item) === name);
    const row = buildTrackRow(
      state,
      name,
      members,
      tracksList,
      legendCallbacks,
      interactionCallbacks,
    );
    state.tracks.push(row);
    trackWrapObserver?.observe(row.canvasWrap);
  }

  updateTrackSelectionHighlight(state);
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
    const axisCanvas = getSharedAxisCanvas();
    if (axisCanvas) drawSharedAxis(axisCanvas, state);
  }
}

function buildTrackRow(
  state: TimelineState,
  name: string,
  members: SeriesInfo[],
  container: HTMLElement,
  legendCallbacks: LegendCallbacks,
  interactionCallbacks: InteractionCallbacks,
): TrackRow {
  const yCfg = getGroupYScale(state, name);
  const heightPx = state.trackHeights.get(name) ?? DEFAULT_TRACK_HEIGHT;

  const legendEl = el("div", {
    cls: "track-legend",
    onclick: () => interactionCallbacks.onSelectTrack(name),
  });
  const uniformBadge = uniformTrackBadge(members, state.derivedOverlay);
  const headerRefs = renderTrackLegendHeader(legendEl, name, state, legendCallbacks, uniformBadge);
  const signalRefs = renderTrackLegendSignals(
    legendEl,
    name,
    members,
    state,
    legendCallbacks,
    uniformBadge !== null,
  );

  const canvasWrap = el("div", { cls: "track-canvas-wrap" });
  const plotEl = el("div", { cls: "track-plot" }, canvasWrap);
  const resizer = el("div", { cls: "track-resizer", title: t("tl.track.resizeTitle") });
  const element = el(
    "div",
    {
      cls: [
        "track-row",
        yCfg.collapsed && "is-collapsed",
        state.selectedTrack === name && "is-selected",
      ]
        .filter(Boolean)
        .join(" "),
    },
    el("div", { cls: "track-body" }, legendEl, plotEl),
    resizer,
  );
  element.dataset.track = name;
  container.append(element);

  element.addEventListener("dragover", (event) => {
    if (!state.dragging) return;
    event.preventDefault();
    if (event.dataTransfer)
      event.dataTransfer.dropEffect = state.dragging.kind === "rtt" ? "copy" : "move";
    element.classList.add("is-drop-target");
  });
  element.addEventListener("dragleave", (event) => {
    if (!element.contains(event.relatedTarget as Node | null))
      element.classList.remove("is-drop-target");
  });
  element.addEventListener("drop", (event) => {
    event.preventDefault();
    element.classList.remove("is-drop-target");
    if (!state.dragging) return;
    if (state.dragging.kind === "series")
      legendCallbacks.onMoveSeriesToTrack(state.dragging.seriesId, name);
    else legendCallbacks.onPlotRttSignal(state.dragging.signalName, name);
    state.dragging = null;
    legendCallbacks.onDragStateChange(false);
  });

  const overlayCanvas = el("canvas", { cls: "track-overlay-canvas" });
  let trackRef: TrackRow | null = null;
  const plot = new CanvasPlot(canvasWrap, {
    width: measureCanvasWrapWidth(canvasWrap),
    height: yCfg.collapsed ? 80 : heightPx,
    padding: { top: 6, right: 8, bottom: 2, left: Y_AXIS_SIZE },
    onDraw: () => {
      if (trackRef) drawTrackOverlay(state, trackRef);
    },
  });
  canvasWrap.append(overlayCanvas);

  const trackObj: TrackRow = {
    name,
    members,
    plot,
    overlayCanvas,
    overRect: null,
    element,
    legendEl,
    plotEl,
    canvasWrap,
    ...signalRefs,
    ...headerRefs,
    heightPx,
    renderedHeightPx: heightPx,
    autoYCache: null,
  };
  trackRef = trackObj;
  drawTrackOverlay(state, trackObj);
  trackAbortControllers.push(attachTrackInteractions(state, trackObj, interactionCallbacks));

  const resizeAc = new AbortController();
  let resizing = false;
  let startY = 0;
  let startH = heightPx;
  resizer.addEventListener(
    "mousedown",
    (e) => {
      if (e.button !== 0 || getGroupYScale(state, name).collapsed) return;
      e.preventDefault();
      resizing = true;
      startY = e.clientY;
      startH = trackObj.renderedHeightPx;
      resizer.classList.add("dragging");
    },
    { signal: resizeAc.signal },
  );
  window.addEventListener(
    "mousemove",
    (e) => {
      if (!resizing) return;
      const nextH = Math.max(
        MIN_TRACK_HEIGHT,
        Math.min(MAX_TRACK_HEIGHT, Math.round(startH + (e.clientY - startY))),
      );
      if (nextH === trackObj.heightPx) return;
      trackObj.heightPx = nextH;
      state.trackHeights.set(name, nextH);
      resizeAllTracks(state);
    },
    { signal: resizeAc.signal },
  );
  window.addEventListener(
    "mouseup",
    () => {
      if (!resizing) return;
      resizing = false;
      resizer.classList.remove("dragging");
      saveTrackHeights(state.trackHeights);
    },
    { signal: resizeAc.signal },
  );
  trackAbortControllers.push(resizeAc);
  return trackObj;
}
