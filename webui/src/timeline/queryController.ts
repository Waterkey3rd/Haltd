/**
 * Headless Timeline data-query and RenderScheduler orchestrator.
 * Bridges live StreamBuffer playback and server LOD/Raw queries to Canvas tracks.
 */

import type { Client, QueryResult, SeriesInfo } from "../client";
import { updateCursorInspector } from "./cursorInspector";
import { updateLegendReadouts } from "./legend";
import { computeQueryLod, FOLLOW_LAG_S, spanSeconds } from "./math";
import { drawOverview } from "./overview";
import { RenderScheduler } from "./scheduler";
import {
  canFollowLiveTarget,
  isDraftSeries,
  isExternalOrLiveDerived,
  isQueryableServerSeries,
} from "./seriesSource";
import { NS, nowSeconds, type RttSignalInfo, setSeriesList, type TimelineState } from "./state";
import {
  applyCachedWaveforms,
  drawQueryResult,
  drawStreamFrame,
  hasHaltsInRange,
  redrawAllOverlays,
  resizeAllTracks,
} from "./tracks";

export { canFollowLiveTarget };

export interface QueryControllerDeps {
  readonly client: Client;
  readonly state: TimelineState;
  onRebuild(): void;
  onRttSignalsChanged?(): void;
  onLayoutChanged?: () => void;
  onLiveTick?: () => void;
  onViewChanged?: () => void;
  onCursorsChanged?: () => void;
}

export interface QueryController {
  readonly scheduler: RenderScheduler;
  resetStreamRenderEnd(): void;
  loadSeries(): Promise<void>;
  hasLiveSources(): boolean;
  executeQuery(): Promise<void>;
  markMotion(): void;
  requestRefresh(): void;
  refresh(): Promise<void>;
}

const queryableIds = (state: TimelineState) =>
  state.tracks.flatMap((tr) => tr.members.filter(isQueryableServerSeries).map((m) => m.seriesId));

const fallbackPlotCssWidth = (state: TimelineState) =>
  Math.max(
    200,
    Math.round((state.tracks[0]?.plot.bbox.width ?? 0) / (devicePixelRatio || 1)) ||
      state.tracks[0]?.plot.width ||
      1000,
  );

export function createQueryController(deps: QueryControllerDeps): QueryController {
  const { client, state } = deps;
  let lastStreamRenderEnd = -Infinity;
  let lastStreamDivision = 0;
  let settleTimer: number | undefined;

  const resetStreamRenderEnd = () => {
    lastStreamRenderEnd = -Infinity;
  };
  const hasLiveSources = () => canFollowLiveTarget(state);

  async function loadSeries(): Promise<void> {
    if (state.offlineView) return;
    lastStreamRenderEnd = -Infinity;
    const reply = await client.call<{ series: SeriesInfo[] }>("timeline.list");
    const offlineIds = new Set(state.derivedOverlay?.offlineSeriesIds ?? []);
    const preserved =
      offlineIds.size > 0 ? state.series.filter((s) => offlineIds.has(s.seriesId)) : [];
    if (
      reply.series.length === 0 &&
      !state.lastConnectedTarget &&
      !state.previewRunId &&
      state.planDraft !== undefined
    ) {
      reply.series = state.planDraft.filter((s) => !isExternalOrLiveDerived(s));
    } else if (reply.series.length > 0) {
      state.planDraft = reply.series;
    } else if (!state.previewRunId && state.planDraft?.some(isDraftSeries)) {
      reply.series = state.planDraft;
    }
    setSeriesList(state, [...reply.series, ...preserved]);
    const liveIds = state.series.filter(isQueryableServerSeries).map((s) => s.seriesId);
    state.streamBuffer.retainSeries([...liveIds, ...preserved.map((s) => s.seriesId)]);
    void client.call("timeline.subscribe", { seriesIds: liveIds, replace: true }).catch(() => {});
    try {
      const rttReply = await client.call<{ signals: RttSignalInfo[] }>("rtt.signals");
      state.rttSignals = rttReply.signals ?? [];
      deps.onRttSignalsChanged?.();
    } catch {
      // RTT signals optional
    }
    deps.onRebuild();
    if (liveIds.length > 0) scheduler.invalidate("query");
  }

  async function executeQuery(): Promise<void> {
    state.querying = true;
    try {
      const ids = queryableIds(state);
      const hasOfflineTraces = state.tracks.some((tr) =>
        tr.members.some((m) => state.streamBuffer.hasTrace(m.seriesId)),
      );
      const plotCssWidth = state.tracks[0]?.plot.bbox.width
        ? Math.round(state.tracks[0].plot.bbox.width / (devicePixelRatio || 1))
        : 0;
      if (ids.length === 0 && hasOfflineTraces && plotCssWidth > 0) {
        drawStreamFrame(state);
        return deps.onViewChanged?.();
      }
      if (ids.length === 0 || plotCssWidth <= 0) return drawOverview(state);

      const offlineViewId = state.offlineView?.viewId;
      const span = spanSeconds(state.division);
      const rawEnd = state.followLive ? nowSeconds(state) - FOLLOW_LAG_S : state.viewEnd;
      if (
        offlineViewId === undefined &&
        state.streamBuffer.canServe(ids, rawEnd - span, state.historyStart)
      ) {
        if (state.followLive) state.viewEnd = rawEnd;
        lastStreamRenderEnd = state.viewEnd;
        lastStreamDivision = state.division;
        drawStreamFrame(state);
        return deps.onViewChanged?.();
      }

      const maxRateHz = state.series.reduce(
        (max, s) => Math.max(max, s.actualMode === "rtt" ? 1000 : s.rateHz || 0),
        0,
      );
      const hasHalts = hasHaltsInRange(state, rawEnd - span, rawEnd);
      const lod = computeQueryLod({
        plotCssWidth,
        spanSec: span,
        maxRateHz,
        inMotion: performance.now() < state.interactingUntil,
        hasHaltsInWindow: hasHalts,
        dpr: devicePixelRatio || 1,
      });
      const expected = maxRateHz > 0 ? Math.ceil(span * maxRateHz) : 0;
      const maxRawPoints =
        !hasHalts && expected > 0 && expected <= 22_000
          ? Math.min(24_000, expected + 128)
          : lod.maxRawPoints;

      const spanNs = Math.round(span * NS);
      if (state.followLive) state.viewEnd = rawEnd;
      let queryWidthPx = lod.widthPx;
      let t0Ns = Math.round((rawEnd - span) * NS);
      let t1Ns = Math.round(rawEnd * NS);
      let viewRangeOverride: { startSec: number; endSec: number } | undefined;
      if (state.followLive && maxRawPoints === 0) {
        const stepNs = Math.max(1, Math.round(spanNs / lod.widthPx));
        queryWidthPx = Math.min(8192, lod.widthPx + 2);
        t0Ns = Math.floor(t0Ns / stepNs) * stepNs;
        t1Ns = t0Ns + queryWidthPx * stepNs;
        viewRangeOverride = { startSec: state.viewEnd - span, endSec: state.viewEnd };
      }
      const followKey =
        state.followLive && maxRawPoints === 0 ? `${t1Ns}:${spanNs}:${queryWidthPx}` : "";
      const canShortCircuit =
        offlineViewId === undefined &&
        followKey !== "" &&
        followKey === state.lastFollowQueryKey &&
        state.lastRevision > 0;
      state.lastFollowQueryKey = followKey;

      const result = await client.call<QueryResult>("timeline.query", {
        seriesIds: ids,
        t0: t0Ns,
        t1: t1Ns,
        widthPx: queryWidthPx,
        ...(offlineViewId !== undefined ? { viewId: offlineViewId } : {}),
        ...(maxRawPoints > 0 ? { maxRawPoints } : {}),
        ...(canShortCircuit ? { ifChangedSince: state.lastRevision } : {}),
      });
      drawQueryResult(state, result, ids, viewRangeOverride);
      deps.onViewChanged?.();
    } catch {
      // Reconnecting; next wake/tick retries.
    } finally {
      state.querying = false;
    }
  }

  const scheduler = new RenderScheduler({
    isHidden: () => document.hidden,
    shouldFollowLive: () => state.followLive && hasLiveSources(),
    advanceLiveClock: (frameTimeMs = performance.now()) => {
      const hasFastHss = state.series.some(
        (s) => (s.actualMode === "hss" || s.actualMode === "probe-timed") && (s.rateHz || 0) >= 200,
      );
      state.viewEnd = state.clockPll.step(
        nowSeconds(state),
        frameTimeMs,
        state.streamBuffer.latestTimeSec,
        hasFastHss,
      );
    },
    renderLiveStream: () => {
      if (state.tracks.length === 0) return false;
      const span = spanSeconds(state.division);
      if (
        state.offlineView ||
        !state.streamBuffer.canServe(queryableIds(state), state.viewEnd - span, state.historyStart)
      ) {
        return false;
      }
      const pixelDtSec = span / fallbackPlotCssWidth(state);
      if (
        state.division !== lastStreamDivision ||
        Math.abs(state.viewEnd - lastStreamRenderEnd) >= pixelDtSec * 0.45
      ) {
        lastStreamRenderEnd = state.viewEnd;
        lastStreamDivision = state.division;
        drawStreamFrame(state);
      } else {
        updateLegendReadouts(state);
      }
      deps.onLiveTick?.();
      return true;
    },
    runQuery: executeQuery,
    applyLayout: () => {
      resizeAllTracks(state);
      deps.onLayoutChanged?.();
    },
    redrawWaveforms: () => applyCachedWaveforms(state),
    redrawOverlays: () => redrawAllOverlays(state),
    updateReadouts: () => updateLegendReadouts(state),
    updateInspector: () => {
      updateCursorInspector(state);
      deps.onCursorsChanged?.();
    },
    getMinLiveIntervalMs: () => {
      const ids = queryableIds(state);
      const span = spanSeconds(state.division);
      if (
        !state.offlineView &&
        ids.length > 0 &&
        state.streamBuffer.canServe(ids, state.viewEnd - span, state.historyStart)
      ) {
        return 0;
      }
      return Math.max(16, Math.min(45, Math.round((span / fallbackPlotCssWidth(state)) * 450)));
    },
  });

  function markMotion(): void {
    state.interactingUntil = performance.now() + 140;
    if (settleTimer !== undefined) window.clearTimeout(settleTimer);
    settleTimer = window.setTimeout(() => {
      settleTimer = undefined;
      if (!state.followLive) scheduler.invalidate("query");
    }, 150);
  }

  function requestRefresh(): void {
    lastStreamRenderEnd = -Infinity;
    markMotion();
    scheduler.invalidate("query", "overlays");
  }

  async function refresh(): Promise<void> {
    lastStreamRenderEnd = -Infinity;
    markMotion();
    const ids = queryableIds(state);
    const span = spanSeconds(state.division);
    const end = state.followLive ? nowSeconds(state) - FOLLOW_LAG_S : state.viewEnd;
    if (
      !state.offlineView &&
      ids.length > 0 &&
      state.streamBuffer.canServe(ids, end - span, state.historyStart)
    ) {
      if (state.followLive) {
        state.viewEnd = end;
        state.clockPll.reset();
      }
      lastStreamRenderEnd = state.viewEnd;
      lastStreamDivision = state.division;
      drawStreamFrame(state);
      deps.onViewChanged?.();
      return scheduler.wake();
    }
    if (!scheduler.isQueryInFlight()) {
      await executeQuery();
      scheduler.wake();
    } else {
      scheduler.invalidate("query", "overlays");
    }
  }

  return {
    scheduler,
    resetStreamRenderEnd,
    loadSeries,
    hasLiveSources,
    executeQuery,
    markMotion,
    requestRefresh,
    refresh,
  };
}
