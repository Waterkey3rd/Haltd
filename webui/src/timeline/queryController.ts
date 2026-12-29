import type { Client, QueryResult, SeriesInfo } from "../client";
import { updateCursorInspector } from "./cursorInspector";
import { type LegendCallbacks, renderRttSignalsDrawer, updateLegendReadouts } from "./legend";
import { computeQueryLod, FOLLOW_LAG_S, spanSeconds } from "./math";
import { drawOverview } from "./overview";
import { RenderScheduler } from "./scheduler";
import {
  hasExternalLiveSource,
  isTargetHalted,
  NS,
  nowSeconds,
  type RttSignalInfo,
  setSeriesList,
  type TimelineState,
} from "./state";
import {
  applyCachedWaveforms,
  drawQueryResult,
  drawStreamFrame,
  hasHaltsInRange,
  redrawAllOverlays,
  resizeAllTracks,
} from "./tracks";

export interface QueryControllerDeps {
  readonly client: Client;
  readonly state: TimelineState;
  onRebuild(): void;
  getLegendCallbacks(): LegendCallbacks;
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

export function canFollowLiveTarget(
  state: Pick<
    TimelineState,
    "lastConnectedTarget" | "sampleRateHz" | "halts" | "tracks" | "series"
  >,
): boolean {
  if (state.tracks.length === 0) return false;
  if (hasExternalLiveSource(state)) return true;
  return (
    state.lastConnectedTarget &&
    state.sampleRateHz > 0 &&
    !isTargetHalted(state) &&
    state.series.some(
      (s) => s.actualMode !== "off" && s.actualMode !== "none" && s.actualMode !== "playback",
    )
  );
}

export function createQueryController(deps: QueryControllerDeps): QueryController {
  const { client, state } = deps;
  let lastStreamRenderEnd = -Infinity;
  let lastStreamDivision = 0;
  let settleTimer: number | undefined;

  function resetStreamRenderEnd(): void {
    lastStreamRenderEnd = -Infinity;
  }

  function hasLiveSources(): boolean {
    return canFollowLiveTarget(state);
  }

  async function loadSeries(): Promise<void> {
    lastStreamRenderEnd = -Infinity;
    const reply = await client.call<{ series: SeriesInfo[] }>("timeline.list");
    const offlineDerivedIds = new Set(state.derivedOverlay?.offlineSeriesIds ?? []);
    const preservedOffline =
      offlineDerivedIds.size > 0
        ? state.series.filter((s) => offlineDerivedIds.has(s.seriesId))
        : [];
    if (
      reply.series.length === 0 &&
      !state.lastConnectedTarget &&
      !state.previewRunId &&
      state.planDraft !== undefined
    ) {
      reply.series = state.planDraft.filter(
        (s) => s.actualMode !== "external" && s.actualMode !== "derived",
      );
    } else if (reply.series.length > 0) {
      state.planDraft = reply.series;
    } else if (!state.previewRunId && state.planDraft?.some((s) => s.seriesId < 0)) {
      reply.series = state.planDraft;
    }
    setSeriesList(state, [...reply.series, ...preservedOffline]);
    const liveIds = state.series
      .filter((s) => s.seriesId >= 0 && s.actualMode !== "none")
      .map((s) => s.seriesId);
    const keepIds = [...liveIds, ...preservedOffline.map((s) => s.seriesId)];
    state.streamBuffer.retainSeries(keepIds);
    void client
      .call("timeline.subscribe", { seriesIds: liveIds, replace: true })
      .catch(() => undefined);
    try {
      const rttReply = await client.call<{ signals: RttSignalInfo[] }>("rtt.signals");
      state.rttSignals = rttReply.signals ?? [];
      renderRttSignalsDrawer(state, deps.getLegendCallbacks());
    } catch {
      // RTT signals optional
    }
    deps.onRebuild();
    if (liveIds.length > 0) {
      scheduler.invalidate("query");
    }
  }

  async function executeQuery(): Promise<void> {
    state.querying = true;
    try {
      const ids = state.tracks.flatMap((t) =>
        t.members.filter((m) => m.seriesId >= 0 && m.actualMode !== "none").map((m) => m.seriesId),
      );
      const offlineIds = state.tracks.flatMap((t) =>
        t.members.filter((m) => state.streamBuffer.hasTrace(m.seriesId)).map((m) => m.seriesId),
      );
      const plotCssWidth = state.tracks[0]?.plot.bbox.width
        ? Math.round(state.tracks[0].plot.bbox.width / (devicePixelRatio || 1))
        : 0;
      if (ids.length === 0 && offlineIds.length > 0 && plotCssWidth > 0) {
        drawStreamFrame(state);
        deps.onViewChanged?.();
        return;
      }
      if (ids.length > 0 && plotCssWidth > 0) {
        const span = spanSeconds(state.division);
        const rawEnd = state.followLive ? nowSeconds(state) - FOLLOW_LAG_S : state.viewEnd;
        if (state.streamBuffer.canServe(ids, rawEnd - span, state.historyStart)) {
          if (state.followLive) state.viewEnd = rawEnd;
          lastStreamRenderEnd = state.viewEnd;
          lastStreamDivision = state.division;
          drawStreamFrame(state);
          deps.onViewChanged?.();
          return;
        }

        const inMotion = performance.now() < state.interactingUntil;
        const maxRateHz = state.series.reduce(
          (max, s) => Math.max(max, s.actualMode === "rtt" ? 1000 : s.rateHz || 0),
          0,
        );
        const hasHalts = hasHaltsInRange(state, rawEnd - span, rawEnd);
        const lod = computeQueryLod({
          plotCssWidth,
          spanSec: span,
          maxRateHz,
          inMotion,
          hasHaltsInWindow: hasHalts,
          dpr: devicePixelRatio || 1,
        });
        // Prefix-backfill StreamBuffer raw history up to 2s/div (22k pts) on demand.
        const expected = maxRateHz > 0 ? Math.ceil(span * maxRateHz) : 0;
        const maxRawPoints =
          !hasHalts && expected > 0 && expected <= 22_000
            ? Math.min(24_000, expected + 128)
            : lod.maxRawPoints;

        const spanNs = Math.round(span * NS);
        let t1Ns: number;
        let t0Ns: number;
        let queryWidthPx = lod.widthPx;
        let viewRangeOverride: { startSec: number; endSec: number } | undefined;
        if (state.followLive && maxRawPoints === 0) {
          state.viewEnd = rawEnd;
          const stepNs = Math.max(1, Math.round(spanNs / lod.widthPx));
          queryWidthPx = Math.min(8192, lod.widthPx + 2);
          t0Ns = Math.floor(Math.round((rawEnd - span) * NS) / stepNs) * stepNs;
          t1Ns = t0Ns + queryWidthPx * stepNs;
          viewRangeOverride = { startSec: state.viewEnd - span, endSec: state.viewEnd };
        } else {
          if (state.followLive) state.viewEnd = rawEnd;
          t1Ns = Math.round(rawEnd * NS);
          t0Ns = Math.round((rawEnd - span) * NS);
        }
        const followKey =
          state.followLive && maxRawPoints === 0 ? `${t1Ns}:${spanNs}:${queryWidthPx}` : "";
        const canShortCircuit =
          followKey !== "" && followKey === state.lastFollowQueryKey && state.lastRevision > 0;
        state.lastFollowQueryKey = followKey;

        const result = await client.call<QueryResult>("timeline.query", {
          seriesIds: ids,
          t0: t0Ns,
          t1: t1Ns,
          widthPx: queryWidthPx,
          ...(maxRawPoints > 0 ? { maxRawPoints } : {}),
          ...(canShortCircuit ? { ifChangedSince: state.lastRevision } : {}),
        });
        drawQueryResult(state, result, ids, viewRangeOverride);
        deps.onViewChanged?.();
      } else {
        drawOverview(state);
      }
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
      const ids = state.tracks.flatMap((t) =>
        t.members.filter((m) => m.seriesId >= 0 && m.actualMode !== "none").map((m) => m.seriesId),
      );
      const span = spanSeconds(state.division);
      const t0 = state.viewEnd - span;
      if (!state.streamBuffer.canServe(ids, t0, state.historyStart)) {
        return false;
      }
      const plotCssWidth = Math.max(
        200,
        Math.round((state.tracks[0]?.plot.bbox.width ?? 0) / (devicePixelRatio || 1)) ||
          state.tracks[0]?.plot.width ||
          1000,
      );
      const pixelDtSec = span / plotCssWidth;
      const movedEnough =
        state.division !== lastStreamDivision ||
        Math.abs(state.viewEnd - lastStreamRenderEnd) >= pixelDtSec * 0.45;
      if (movedEnough) {
        lastStreamRenderEnd = state.viewEnd;
        lastStreamDivision = state.division;
        drawStreamFrame(state);
      } else {
        updateLegendReadouts(state);
      }
      deps.onLiveTick?.();
      return true;
    },
    runQuery: () => executeQuery(),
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
      const ids = state.tracks.flatMap((t) =>
        t.members.filter((m) => m.seriesId >= 0 && m.actualMode !== "none").map((m) => m.seriesId),
      );
      const span = spanSeconds(state.division);
      const t0 = state.viewEnd - span;
      if (ids.length > 0 && state.streamBuffer.canServe(ids, t0, state.historyStart)) {
        return 0;
      }
      const plotCssWidth = Math.max(
        200,
        Math.round((state.tracks[0]?.plot.bbox.width ?? 0) / (devicePixelRatio || 1)) ||
          state.tracks[0]?.plot.width ||
          1000,
      );
      const pixelDtSec = span / plotCssWidth;
      return Math.max(16, Math.min(45, Math.round(pixelDtSec * 450)));
    },
  });

  function markMotion(): void {
    state.interactingUntil = performance.now() + 140;
    if (settleTimer !== undefined) {
      window.clearTimeout(settleTimer);
    }
    settleTimer = window.setTimeout(() => {
      settleTimer = undefined;
      if (!state.followLive) {
        scheduler.invalidate("query");
      }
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
    const ids = state.tracks.flatMap((t) =>
      t.members.filter((m) => m.actualMode !== "none").map((m) => m.seriesId),
    );
    const span = spanSeconds(state.division);
    const end = state.followLive ? nowSeconds(state) - FOLLOW_LAG_S : state.viewEnd;
    if (ids.length > 0 && state.streamBuffer.canServe(ids, end - span, state.historyStart)) {
      if (state.followLive) {
        state.viewEnd = end;
        state.clockPll.reset();
      }
      lastStreamRenderEnd = state.viewEnd;
      lastStreamDivision = state.division;
      drawStreamFrame(state);
      deps.onViewChanged?.();
      scheduler.wake();
      return;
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
