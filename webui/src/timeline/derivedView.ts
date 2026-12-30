/**
 * Unified data model & pure cursor-sync / virtual-table helpers for mounting
 * derived views (`Waveform`, `Span`, `Table`, `DiagnosticCard`) onto Timeline.
 */

import type { SeriesInfo } from "../client";
import type { FrameTable, Interval, OperatorResult, Trace } from "./analysis/model";
import { NS, setSeriesList, type TimelineState } from "./state";

export const OFFLINE_DERIVED_ID_BASE = -1000;
export const DERIVED_ROW_HEIGHT = 24;

export function tableWindow(count: number, scrollTop: number) {
  const start = Math.max(0, Math.min(Math.floor(scrollTop / DERIVED_ROW_HEIGHT) - 6, count - 32));
  const end = Math.min(count, start + 32);
  return {
    start,
    end,
    above: start * DERIVED_ROW_HEIGHT,
    below: (count - end) * DERIVED_ROW_HEIGHT,
  };
}

export interface DerivedSpanView {
  readonly id: string;
  readonly startSec: number;
  readonly endSec: number;
  readonly label: string;
  readonly detail: string;
  readonly severity: "info" | "warn" | "error";
}

export interface DerivedDiagnosticView {
  readonly id: string;
  readonly title: string;
  readonly severity: "info" | "warn" | "error";
  readonly tSec: number | null;
  readonly summary: string;
  readonly metrics?: Record<string, unknown>;
  readonly evidence?: unknown[];
  readonly note: string;
}

export interface DerivedTableView {
  readonly id: string;
  readonly name: string;
  readonly columns: string[];
  readonly rows: { tSec: number; tNs: number; cells: Record<string, unknown> }[];
}

export interface DerivedOverlayState {
  readonly source: "live" | "offline";
  readonly label: string;
  readonly cacheHit?: boolean;
  readonly tentative: boolean;
  readonly lateArrivals: number;
  readonly subscriberSkipped: number;
  readonly originNs: number;
  readonly spans: DerivedSpanView[];
  readonly tables: DerivedTableView[];
  readonly diagnostics: DerivedDiagnosticView[];
  readonly warnings: string[];
  readonly offlineSeriesIds: number[];
}

export interface RawDiagnosticCard {
  id: string;
  title: string;
  summary: string;
  severity: string;
  tNs?: number | null;
  tRelNs?: number | null;
  metrics?: Record<string, unknown>;
  evidence?: unknown[];
  note: string;
}

export interface LiveOverlayPayload {
  operatorId: string;
  tentative: boolean;
  lateArrivals: number;
  subscriberSkipped: number;
  spans: Interval[];
  tables: FrameTable[];
  diagnostics: RawDiagnosticCard[];
  warnings: string[];
}

const normSev = (raw?: string): "info" | "warn" | "error" => {
  const s = (raw ?? "info").toLowerCase();
  return s === "error" ? "error" : s === "warn" || s === "warning" ? "warn" : "info";
};
const relSec = (rawNs: number, relNs: number | null | undefined, originNs: number) =>
  (typeof relNs === "number" ? relNs : rawNs - originNs) / NS;

function minTimeNsOf(
  waveforms: readonly Trace[],
  spans: readonly Interval[],
  tables: readonly FrameTable[],
  diagnostics: readonly RawDiagnosticCard[],
): number {
  let min = Infinity;
  for (const wf of waveforms) for (const p of wf.points) if (p.tNs < min) min = p.tNs;
  for (const sp of spans) if (sp.startNs < min) min = sp.startNs;
  for (const tbl of tables) for (const r of tbl.rows) if (r.tNs < min) min = r.tNs;
  for (const c of diagnostics) if (typeof c.tNs === "number" && c.tNs < min) min = c.tNs;
  return Number.isFinite(min) ? min : 0;
}

const normSpans = (
  spans: readonly Interval[],
  originNs: number,
  note?: (t: number) => void,
): DerivedSpanView[] =>
  spans.map((s) => {
    const startSec = relSec(s.startNs, s.startRelNs, originNs);
    const endSec = relSec(s.endNs, s.endRelNs, originNs);
    note?.(startSec);
    note?.(endSec);
    return {
      id: s.id,
      startSec,
      endSec,
      label: s.label,
      detail: s.detail,
      severity: normSev(s.severity),
    };
  });

const normTables = (
  tables: readonly FrameTable[],
  originNs: number,
  prefix?: string,
  note?: (t: number) => void,
): DerivedTableView[] =>
  tables.map((tbl) => ({
    id: prefix ? `${prefix}:${tbl.id}` : tbl.id,
    name: prefix ? `${prefix} · ${tbl.name}` : tbl.name,
    columns: tbl.columns,
    rows: tbl.rows.map((r) => {
      const tSec = relSec(r.tNs, r.tRelNs, originNs);
      note?.(tSec);
      return { tSec, tNs: r.tNs, cells: r.cells };
    }),
  }));

const normDiags = (
  cards: readonly RawDiagnosticCard[],
  originNs: number,
  prefix?: string,
  note?: (t: number) => void,
): DerivedDiagnosticView[] =>
  cards.map((c) => {
    const tSec = typeof c.tNs === "number" ? relSec(c.tNs, c.tRelNs, originNs) : null;
    if (tSec !== null) note?.(tSec);
    return {
      id: prefix ? `${prefix}:${c.id}` : c.id,
      title: c.title,
      severity: normSev(c.severity),
      tSec,
      summary: c.summary,
      metrics: c.metrics,
      evidence: c.evidence,
      note: c.note,
    };
  });

export function buildOfflineDerivedOverlay(result: OperatorResult) {
  const d = result.derived;
  const originNs = result.originNs ?? minTimeNsOf(d.waveforms, d.spans, d.tables, d.diagnostics);
  let minSec = Infinity;
  let maxSec = -Infinity;
  const note = (t: number) => {
    if (t < minSec) minSec = t;
    if (t > maxSec) maxSec = t;
  };
  const traces: { series: SeriesInfo; ts: Float64Array; vs: Float64Array }[] = [];
  const offlineSeriesIds: number[] = [];

  d.waveforms.forEach((wf, idx) => {
    const seriesId = OFFLINE_DERIVED_ID_BASE - idx;
    offlineSeriesIds.push(seriesId);
    const ts = new Float64Array(wf.points.length);
    const vs = new Float64Array(wf.points.length);
    for (let i = 0; i < wf.points.length; i++) {
      const pt = wf.points[i];
      const tSec = relSec(pt.tNs, pt.tRelNs, originNs);
      ts[i] = tSec;
      vs[i] = pt.invalid || pt.value === null ? Number.NaN : pt.value;
      note(tSec);
    }
    traces.push({
      series: {
        seriesId,
        name: wf.unit ? `${wf.name} (${wf.unit})` : wf.name,
        root: wf.id,
        mode: "derived",
        actualMode: "derived",
        rateHz: 0,
        error: null,
        group: `derived:${d.runId.slice(-8)}`,
        color: null,
      },
      ts,
      vs,
    });
  });

  return {
    overlay: {
      source: "offline" as const,
      label: d.runId,
      cacheHit: result.cacheHit,
      tentative: false,
      lateArrivals: 0,
      subscriberSkipped: 0,
      originNs,
      spans: normSpans(d.spans, originNs, note),
      tables: normTables(d.tables, originNs, undefined, note),
      diagnostics: normDiags(d.diagnostics, originNs, undefined, note),
      warnings: d.warnings,
      offlineSeriesIds,
    },
    traces,
    minSec: Number.isFinite(minSec) ? minSec : 0,
    maxSec: Number.isFinite(maxSec) ? maxSec : 0,
  };
}

export function buildLiveDerivedOverlay(
  overlays: readonly LiveOverlayPayload[],
  daemonOriginNs: number,
): DerivedOverlayState | null {
  if (!overlays.length) return null;
  const spans: DerivedSpanView[] = [];
  const tables: DerivedTableView[] = [];
  const diagnostics: DerivedDiagnosticView[] = [];
  const warnings: string[] = [];
  let lateArrivals = 0;
  let subscriberSkipped = 0;
  let tentative = false;
  for (const ov of overlays) {
    tentative = tentative || ov.tentative;
    lateArrivals += ov.lateArrivals;
    subscriberSkipped += ov.subscriberSkipped;
    spans.push(...normSpans(ov.spans, daemonOriginNs));
    tables.push(...normTables(ov.tables, daemonOriginNs, ov.operatorId));
    diagnostics.push(...normDiags(ov.diagnostics, daemonOriginNs, ov.operatorId));
    for (const w of ov.warnings) warnings.push(`[${ov.operatorId}] ${w}`);
  }
  return {
    source: "live",
    label: overlays.map((o) => o.operatorId).join(", "),
    tentative,
    lateArrivals,
    subscriberSkipped,
    originNs: daemonOriginNs,
    spans,
    tables,
    diagnostics,
    warnings,
    offlineSeriesIds: [],
  };
}

export function mountOfflineDerivedOnTimeline(state: TimelineState, result: OperatorResult) {
  clearOfflineDerivedFromTimeline(state);
  const built = buildOfflineDerivedOverlay(result);
  state.derivedOverlay = built.overlay;
  if (built.traces.length) {
    setSeriesList(state, [...state.series, ...built.traces.map((t) => t.series)]);
    for (const tr of built.traces) state.streamBuffer.mountTrace(tr.series.seriesId, tr.ts, tr.vs);
  }
  return { minSec: built.minSec, maxSec: built.maxSec };
}

export function clearOfflineDerivedFromTimeline(state: TimelineState): void {
  const prevIds = new Set(state.derivedOverlay?.offlineSeriesIds ?? []);
  if (prevIds.size) {
    setSeriesList(
      state,
      state.series.filter((s) => !prevIds.has(s.seriesId)),
    );
    state.streamBuffer.retainSeries(state.series.map((s) => s.seriesId));
  }
  state.derivedOverlay = null;
}

export function nearestTableRowIndex(
  rows: readonly { tSec: number }[],
  cursorSec: number | null,
): number {
  if (cursorSec === null || !rows.length) return -1;
  let lo = 0;
  let hi = rows.length - 1;
  while (lo < hi) {
    const mid = (lo + hi) >>> 1;
    if (rows[mid].tSec < cursorSec) lo = mid + 1;
    else hi = mid;
  }
  return lo > 0 && Math.abs(rows[lo - 1].tSec - cursorSec) <= Math.abs(rows[lo].tSec - cursorSec)
    ? lo - 1
    : lo;
}
