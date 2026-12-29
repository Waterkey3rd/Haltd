/**
 * Unified data model & pure cursor-sync helpers for mounting the 4 generic derived views
 * (`Waveform`, `Span`, `Table`, `DiagnosticCard`) directly onto the main Timeline.
 *
 * Shared by both live real-time operators (`source.derivedOverlays`) and offline
 * `analyze.operator` results (SSOT — replaces the isolated miniature modal canvas).
 */

import type { SeriesInfo } from "../client";
import type { FrameTable, Interval, OperatorResult, Trace } from "./analysis/model";
import { NS, setSeriesList, type TimelineState } from "./state";

export const OFFLINE_DERIVED_ID_BASE = -1000;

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

function normSeverity(raw: string | undefined): "info" | "warn" | "error" {
  const s = (raw ?? "info").toLowerCase();
  if (s === "error") return "error";
  if (s === "warn" || s === "warning") return "warn";
  return "info";
}

function relSec(rawNs: number, relNs: number | null | undefined, originNs: number): number {
  return (typeof relNs === "number" ? relNs : rawNs - originNs) / NS;
}

function minTimeNsOf(
  waveforms: readonly Trace[],
  spans: readonly Interval[],
  tables: readonly FrameTable[],
  diagnostics: readonly RawDiagnosticCard[],
): number {
  let minNs = Infinity;
  for (const wf of waveforms) {
    for (const p of wf.points) {
      if (p.tNs < minNs) minNs = p.tNs;
    }
  }
  for (const sp of spans) {
    if (sp.startNs < minNs) minNs = sp.startNs;
  }
  for (const tbl of tables) {
    for (const r of tbl.rows) {
      if (r.tNs < minNs) minNs = r.tNs;
    }
  }
  for (const card of diagnostics) {
    if (typeof card.tNs === "number" && card.tNs < minNs) minNs = card.tNs;
  }
  return Number.isFinite(minNs) ? minNs : 0;
}

function normalizeSpans(
  spans: readonly Interval[],
  originNs: number,
  noteTime?: (t: number) => void,
): DerivedSpanView[] {
  return spans.map((s) => {
    const startSec = relSec(s.startNs, s.startRelNs, originNs);
    const endSec = relSec(s.endNs, s.endRelNs, originNs);
    noteTime?.(startSec);
    noteTime?.(endSec);
    return {
      id: s.id,
      startSec,
      endSec,
      label: s.label,
      detail: s.detail,
      severity: normSeverity(s.severity),
    };
  });
}

function normalizeTables(
  tables: readonly FrameTable[],
  originNs: number,
  prefix?: string,
  noteTime?: (t: number) => void,
): DerivedTableView[] {
  return tables.map((tbl) => ({
    id: prefix ? `${prefix}:${tbl.id}` : tbl.id,
    name: prefix ? `${prefix} · ${tbl.name}` : tbl.name,
    columns: tbl.columns,
    rows: tbl.rows.map((r) => {
      const tSec = relSec(r.tNs, r.tRelNs, originNs);
      noteTime?.(tSec);
      return { tSec, tNs: r.tNs, cells: r.cells };
    }),
  }));
}

function normalizeDiagnostics(
  cards: readonly RawDiagnosticCard[],
  originNs: number,
  prefix?: string,
  noteTime?: (t: number) => void,
): DerivedDiagnosticView[] {
  return cards.map((c) => {
    const tSec = typeof c.tNs === "number" ? relSec(c.tNs, c.tRelNs, originNs) : null;
    if (tSec !== null) noteTime?.(tSec);
    return {
      id: prefix ? `${prefix}:${c.id}` : c.id,
      title: c.title,
      severity: normSeverity(c.severity),
      tSec,
      summary: c.summary,
      metrics: c.metrics,
      evidence: c.evidence,
      note: c.note,
    };
  });
}

/** Convert an offline `analyze.operator` result into a Timeline-aligned overlay state. */
export function buildOfflineDerivedOverlay(result: OperatorResult): {
  overlay: DerivedOverlayState;
  traces: { series: SeriesInfo; ts: Float64Array; vs: Float64Array }[];
  minSec: number;
  maxSec: number;
} {
  const d = result.derived;
  const originNs = result.originNs ?? minTimeNsOf(d.waveforms, d.spans, d.tables, d.diagnostics);

  let minSec = Infinity;
  let maxSec = -Infinity;
  const noteTime = (t: number) => {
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
      noteTime(tSec);
    }
    const label = wf.unit ? `${wf.name} (${wf.unit})` : wf.name;
    traces.push({
      series: {
        seriesId,
        name: label,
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

  const spans = normalizeSpans(d.spans, originNs, noteTime);
  const tables = normalizeTables(d.tables, originNs, undefined, noteTime);
  const diagnostics = normalizeDiagnostics(d.diagnostics, originNs, undefined, noteTime);

  return {
    overlay: {
      source: "offline",
      label: d.runId,
      cacheHit: result.cacheHit,
      tentative: false,
      lateArrivals: 0,
      subscriberSkipped: 0,
      originNs,
      spans,
      tables,
      diagnostics,
      warnings: d.warnings,
      offlineSeriesIds,
    },
    traces,
    minSec: Number.isFinite(minSec) ? minSec : 0,
    maxSec: Number.isFinite(maxSec) ? maxSec : 0,
  };
}

/** Merge live operator overlays from `source.derivedOverlays` into Timeline seconds. */
export function buildLiveDerivedOverlay(
  overlays: readonly LiveOverlayPayload[],
  daemonOriginNs: number,
): DerivedOverlayState | null {
  if (overlays.length === 0) return null;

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
    spans.push(...normalizeSpans(ov.spans, daemonOriginNs));
    tables.push(...normalizeTables(ov.tables, daemonOriginNs, ov.operatorId));
    diagnostics.push(...normalizeDiagnostics(ov.diagnostics, daemonOriginNs, ov.operatorId));
    for (const w of ov.warnings) {
      warnings.push(`[${ov.operatorId}] ${w}`);
    }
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

/** Mount offline derived waveforms & spans directly onto the main Timeline state. */
export function mountOfflineDerivedOnTimeline(
  state: TimelineState,
  result: OperatorResult,
): { minSec: number; maxSec: number } {
  clearOfflineDerivedFromTimeline(state);
  const built = buildOfflineDerivedOverlay(result);
  state.derivedOverlay = built.overlay;

  if (built.traces.length > 0) {
    const merged = [...state.series, ...built.traces.map((t) => t.series)];
    setSeriesList(state, merged);
    for (const tr of built.traces) {
      state.streamBuffer.mountTrace(tr.series.seriesId, tr.ts, tr.vs);
    }
  }
  return { minSec: built.minSec, maxSec: built.maxSec };
}

/** Remove any mounted offline derived series and clear overlay state. */
export function clearOfflineDerivedFromTimeline(state: TimelineState): void {
  const prevIds = new Set(state.derivedOverlay?.offlineSeriesIds ?? []);
  if (prevIds.size > 0) {
    setSeriesList(
      state,
      state.series.filter((s) => !prevIds.has(s.seriesId)),
    );
    state.streamBuffer.retainSeries(state.series.map((s) => s.seriesId));
  }
  state.derivedOverlay = null;
}

/** Binary search for the table row index closest to `cursorSec` (returns -1 when empty). */
export function nearestTableRowIndex(
  rows: readonly { tSec: number }[],
  cursorSec: number | null,
): number {
  if (cursorSec === null || rows.length === 0) return -1;
  let lo = 0;
  let hi = rows.length - 1;
  while (lo < hi) {
    const mid = (lo + hi) >>> 1;
    if (rows[mid].tSec < cursorSec) {
      lo = mid + 1;
    } else {
      hi = mid;
    }
  }
  if (lo > 0 && Math.abs(rows[lo - 1].tSec - cursorSec) <= Math.abs(rows[lo].tSec - cursorSec)) {
    return lo - 1;
  }
  return lo;
}
