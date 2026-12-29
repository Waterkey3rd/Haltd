import type { BackendSeriesStats, QueryResult, SeriesInfo, TimelineEvent } from "../client";
import type { CanvasTheme } from "../theme";
import type { CanvasPlot } from "./canvasPlot";
import { pxToTime, valueAtColumns } from "./math";
import { LiveClockPll, StreamBuffer } from "./streamBuffer";

export { hasExternalLiveSource } from "./seriesSource";

export const NS = 1e9;
export const DEFAULT_GROUP = "default";
export const Y_AXIS_SIZE = 56;
export const DEFAULT_TRACK_HEIGHT = 160;
export const MIN_TRACK_HEIGHT = 80;
export const MAX_TRACK_HEIGHT = 600;
export const EXPR_HISTORY_KEY = "haltd.timeline.exprHistory";
export const LEGEND_WIDTH_KEY = "haltd.timeline.legendWidth";
export const TRACK_HEIGHTS_KEY = "haltd.timeline.trackHeights";

export interface Halted {
  from: number;
  to: number | null;
}

export interface Pin {
  id: number;
  t: number;
  label: string;
}

export interface YScaleConfig {
  auto: boolean;
  min: number;
  max: number;
  collapsed: boolean;
}

export interface RttSignalInfo {
  name: string;
  value: number | null;
  seriesId: number | null;
}

export interface LegendSignalDom {
  row: HTMLElement;
  checkbox: HTMLInputElement;
  swatch: HTMLInputElement;
  soloBtn: HTMLButtonElement;
  valueEl: HTMLElement;
  lastText: string;
}

export interface TrackRow {
  name: string;
  members: SeriesInfo[];
  plot: CanvasPlot;
  overlayCanvas: HTMLCanvasElement;
  overRect: DOMRect | null;
  element: HTMLElement;
  legendEl: HTMLElement;
  plotEl: HTMLElement;
  canvasWrap: HTMLElement;
  legendSignals: Map<number, LegendSignalDom>;
  legendValues: Map<number, HTMLElement>;
  legendCards: Map<number, HTMLElement>;
  yAutoBtn: HTMLButtonElement;
  yRangeWrap: HTMLElement;
  yMinInput: HTMLInputElement;
  yMaxInput: HTMLInputElement;
  heightPx: number;
  renderedHeightPx: number;
  autoYCache: { min: number; max: number } | null;
}

export interface OfflineViewState {
  viewId: number;
  runId: string;
  dir: string;
  totalSamples: number;
  completenessStatus: string;
  originNs: number;
  durationSec: number;
  rttChannels: { channel: number; name: string }[];
}

export interface TimelineState {
  canvasTheme: CanvasTheme;
  series: SeriesInfo[];
  seriesIndexById: Map<number, number>;
  rttSignals: RttSignalInfo[];
  hidden: Set<number>;
  soloSeriesId: number | null;
  selectedSeriesId: number | null;
  selectedTrack: string | null;
  tracks: TrackRow[];
  groupYScales: Map<string, YScaleConfig>;
  trackHeights: Map<string, number>;
  followLive: boolean;
  division: number;
  splitLanes: boolean;
  showBands: boolean;
  seriesFilter: string;
  viewEnd: number;
  historyStart: number;
  serverNow: number;
  serverNowAt: number;
  halts: Halted[];
  markers: TimelineEvent[];
  allEvents: TimelineEvent[];
  cursorA: number | null;
  cursorB: number | null;
  sampleCursor: number | null;
  sampleCursorPinned: boolean;
  pins: Pin[];
  nextPinId: number;
  hoverTime: number | null;
  hoverRelX: number | null;
  hoverTrack: string | null;
  boxSelect: { groupName: string; x0: number; x1: number } | null;
  querying: boolean;
  lastQuery: number;
  lastColumns: { result: QueryResult; xs: Float64Array } | null;
  streamBuffer: StreamBuffer;
  clockPll: LiveClockPll;
  interactingUntil: number;
  lastRevision: number;
  lastFollowQueryKey: string;
  scratchXs: Float64Array;
  cursorRangeStats: Map<number, BackendSeriesStats>;
  cursorRangeStatsKey: string;
  recording: boolean;
  recordingStartedAt: number | null;
  recordingSamples: number;
  recordingDropped: number;
  recordActionSeq: number;
  pendingControl?: import("./brokerControl").PendingControl;
  requestingControl?: boolean;
  planDraft?: SeriesInfo[];
  previewRunId?: string;
  previewBusy?: boolean;
  /** Active client-private HLREC v3 offline replay view (isolated from live sampling). */
  offlineView?: OfflineViewState;
  sampleRateHz: number;
  workspace: string | null;
  lastConnectedTarget: boolean;
  activePresetName: string | null;
  savedPresetSnapshot: string | null;
  exprHistory: string[];
  /** Currently dragged signal or RTT signal name. */
  dragging: { kind: "series"; seriesId: number } | { kind: "rtt"; signalName: string } | null;
  /** Live or offline derived views (Spans, Tables, Diagnostics, offline Waveforms) mounted on Timeline. */
  derivedOverlay: import("./derivedView").DerivedOverlayState | null;
}

export function getTrackOverRect(track: TrackRow): DOMRect {
  if (!track.overRect || track.overRect.width <= 0) {
    track.overRect = track.plot.over.getBoundingClientRect();
  }
  return track.overRect;
}

export function loadExprHistory(): string[] {
  try {
    const raw = localStorage.getItem(EXPR_HISTORY_KEY);
    if (raw) {
      const parsed = JSON.parse(raw);
      if (Array.isArray(parsed)) {
        return parsed.filter((x): x is string => typeof x === "string").slice(0, 24);
      }
    }
  } catch {
    // Ignore storage errors
  }
  return [];
}

export function saveExprHistory(history: string[]): void {
  try {
    localStorage.setItem(EXPR_HISTORY_KEY, JSON.stringify(history));
  } catch {
    // Ignore storage errors
  }
}

export function loadTrackHeights(): Map<string, number> {
  const map = new Map<string, number>();
  try {
    const raw = localStorage.getItem(TRACK_HEIGHTS_KEY);
    if (raw) {
      const parsed = JSON.parse(raw) as Record<string, unknown>;
      for (const [k, v] of Object.entries(parsed)) {
        if (typeof v === "number" && Number.isFinite(v)) {
          map.set(k, Math.max(MIN_TRACK_HEIGHT, Math.min(MAX_TRACK_HEIGHT, Math.round(v))));
        }
      }
    }
  } catch {
    // Ignore storage errors
  }
  return map;
}

export function saveTrackHeights(heights: Map<string, number>): void {
  try {
    const obj: Record<string, number> = {};
    for (const [k, v] of heights.entries()) {
      obj[k] = v;
    }
    localStorage.setItem(TRACK_HEIGHTS_KEY, JSON.stringify(obj));
  } catch {
    // Ignore storage errors
  }
}

export function createInitialState(canvasTheme: CanvasTheme): TimelineState {
  return {
    canvasTheme,
    series: [],
    seriesIndexById: new Map(),
    rttSignals: [],
    hidden: new Set(),
    soloSeriesId: null,
    selectedSeriesId: null,
    selectedTrack: null,
    tracks: [],
    groupYScales: new Map(),
    trackHeights: loadTrackHeights(),
    followLive: true,
    division: 0.5,
    splitLanes: false,
    showBands: false,
    seriesFilter: "",
    viewEnd: 0,
    historyStart: 0,
    serverNow: 0,
    serverNowAt: performance.now(),
    halts: [],
    markers: [],
    allEvents: [],
    cursorA: null,
    cursorB: null,
    sampleCursor: null,
    sampleCursorPinned: false,
    pins: [],
    nextPinId: 1,
    hoverTime: null,
    hoverRelX: null,
    hoverTrack: null,
    boxSelect: null,
    querying: false,
    lastQuery: 0,
    lastColumns: null,
    streamBuffer: new StreamBuffer(),
    clockPll: new LiveClockPll(),
    interactingUntil: 0,
    lastRevision: 0,
    lastFollowQueryKey: "",
    scratchXs: new Float64Array(0),
    cursorRangeStats: new Map(),
    cursorRangeStatsKey: "",
    recording: false,
    recordingStartedAt: null,
    recordingSamples: 0,
    recordingDropped: 0,
    recordActionSeq: 0,
    sampleRateHz: 1000,
    workspace: null,
    lastConnectedTarget: false,
    activePresetName: null,
    savedPresetSnapshot: null,
    exprHistory: loadExprHistory(),
    dragging: null,
    derivedOverlay: null,
  };
}

export function nowSeconds(state: TimelineState): number {
  return state.serverNow + (performance.now() - state.serverNowAt) / 1000;
}

export function isTargetHalted(state: Pick<TimelineState, "halts">): boolean {
  const last = state.halts[state.halts.length - 1];
  return Boolean(last && last.to === null);
}

export function isSeriesVisible(state: TimelineState, item: SeriesInfo): boolean {
  if (state.soloSeriesId !== null) {
    return item.seriesId === state.soloSeriesId;
  }
  return !state.hidden.has(item.seriesId);
}

export function effectiveGroupOf(state: TimelineState, item: SeriesInfo): string {
  if (state.splitLanes) {
    return item.name;
  }
  return item.group && item.group.trim() ? item.group.trim() : DEFAULT_GROUP;
}

export function getGroupYScale(state: TimelineState, name: string): YScaleConfig {
  let cfg = state.groupYScales.get(name);
  if (!cfg) {
    cfg = { auto: true, min: -1, max: 1, collapsed: false };
    state.groupYScales.set(name, cfg);
  }
  return cfg;
}

export function setSeriesList(state: TimelineState, series: SeriesInfo[]): void {
  state.series = series;
  state.seriesIndexById.clear();
  for (let i = 0; i < series.length; i++) {
    state.seriesIndexById.set(series[i].seriesId, i);
  }
}

export function colorOf(state: TimelineState, item: SeriesInfo, index?: number): string {
  const palette = state.canvasTheme.palette;
  const resolved = index ?? state.seriesIndexById.get(item.seriesId) ?? 0;
  return item.color ?? palette[Math.max(0, resolved) % palette.length];
}

export function toHexColor(color: string): string {
  if (/^#[0-9a-fA-F]{6}$/.test(color)) return color;
  if (/^#[0-9a-fA-F]{8}$/.test(color)) return color.slice(0, 7);
  return "#4dabf7";
}

export function withAlpha(color: string, alphaHex: string): string {
  return toHexColor(color) + alphaHex;
}

export function syncHoverTimeFromRelX(state: TimelineState): number | null {
  if (state.hoverRelX === null) {
    return state.hoverTime;
  }
  const plot = state.tracks[0]?.plot;
  if (!plot) {
    return state.hoverTime;
  }
  const min = plot.scales.x.min;
  const max = plot.scales.x.max;
  const cssWidth = plot.bbox.width / (devicePixelRatio || 1);
  if (min !== undefined && max !== undefined && max > min && cssWidth > 0) {
    state.hoverTime = pxToTime(state.hoverRelX, cssWidth, min, max);
  } else {
    state.hoverTime = plot.posToVal(state.hoverRelX, "x");
  }
  return state.hoverTime;
}

export function valueAt(state: TimelineState, item: SeriesInfo, seconds: number): number | null {
  const streamVal = state.streamBuffer.valueAt(item.seriesId, seconds);
  if (state.streamBuffer.hasTrace(item.seriesId)) return streamVal;
  if (
    streamVal !== null &&
    (!state.lastColumns || seconds >= state.streamBuffer.earliestTimeSec - 0.005)
  ) {
    return streamVal;
  }
  if (!state.lastColumns) {
    return streamVal;
  }
  return valueAtColumns(
    state.lastColumns.xs,
    state.lastColumns.result.series.get(item.seriesId),
    seconds,
    Boolean(state.lastColumns.result.raw),
  );
}

export function legendReadoutTime(state: TimelineState): number | null {
  if (state.hoverTime !== null) {
    return state.hoverTime;
  }
  if (state.sampleCursor !== null) {
    return state.sampleCursor;
  }
  return null;
}

export function addPin(state: Pick<TimelineState, "pins" | "nextPinId">, t: number): Pin {
  const id = state.nextPinId++;
  const pin: Pin = { id, t, label: `M${id}` };
  state.pins.push(pin);
  return pin;
}

export function removePin(state: Pick<TimelineState, "pins">, id: number): boolean {
  const index = state.pins.findIndex((p) => p.id === id);
  if (index < 0) return false;
  state.pins.splice(index, 1);
  return true;
}

export function clearAllPins(
  state: Pick<TimelineState, "pins" | "nextPinId" | "sampleCursor" | "sampleCursorPinned">,
): void {
  state.pins = [];
  state.nextPinId = 1;
  state.sampleCursor = null;
  state.sampleCursorPinned = false;
}

export function nextCustomTrackName(state: TimelineState, baseHint?: string): string {
  const existing = new Set(state.series.map((s) => effectiveGroupOf(state, s)));
  const cleanHint = baseHint?.replace(/[^A-Za-z0-9_:.]/g, "_") ?? "";
  if (cleanHint && !existing.has(cleanHint)) {
    return cleanHint;
  }
  let idx = 1;
  while (existing.has(`track-${idx}`)) {
    idx++;
  }
  return `track-${idx}`;
}
