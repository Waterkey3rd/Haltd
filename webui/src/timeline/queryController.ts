/**
 * Timeline data-query and RenderScheduler orchestrator.
 */

import type { QueryResult, SeriesInfo } from "../client";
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
import type { TimelineStore } from "./store";
import {
  applyCachedWaveforms,
  drawQueryResult,
  drawStreamFrame,
  hasHaltsInRange,
  redrawAllOverlays,
  resizeAllTracks,
} from "./tracks";

export { canFollowLiveTarget };

const queryableIds = (state: TimelineState) =>
  state.tracks.flatMap((tr) => tr.members.filter(isQueryableServerSeries).map((m) => m.seriesId));

const fallbackPlotCssWidth = (state: TimelineState) =>
  Math.max(
    200,
    Math.round((state.tracks[0]?.plot.bbox.width ?? 0) / (devicePixelRatio || 1)) ||
      state.tracks[0]?.plot.width ||
      1000,
  );

export class QueryController {
  readonly scheduler: RenderScheduler;
  private lastStreamRenderEnd = -Infinity;
  private lastStreamDivision = 0;
  private settleTimer: number | undefined;
  private lastTableUpdate = 0;

  constructor(private readonly store: TimelineStore) {
    const { state } = store;
    this.scheduler = new RenderScheduler({
      isHidden: () => document.hidden,
      shouldFollowLive: () => state.followLive && canFollowLiveTarget(state),
      advanceLiveClock: (frameTimeMs = performance.now()) => {
        const fast = state.series.some(
          (s) =>
            (s.actualMode === "hss" || s.actualMode === "probe-timed") && (s.rateHz || 0) >= 200,
        );
        state.viewEnd = state.clockPll.step(
          nowSeconds(state),
          frameTimeMs,
          state.streamBuffer.latestTimeSec,
          fast,
        );
      },
      renderLiveStream: () => {
        if (state.tracks.length === 0) return false;
        const span = spanSeconds(state.division);
        if (
          state.offlineView ||
          !state.streamBuffer.canServe(
            queryableIds(state),
            state.viewEnd - span,
            state.historyStart,
          )
        ) {
          return false;
        }
        const pixelDtSec = span / fallbackPlotCssWidth(state);
        if (
          state.division !== this.lastStreamDivision ||
          Math.abs(state.viewEnd - this.lastStreamRenderEnd) >= pixelDtSec * 0.45
        ) {
          this.lastStreamRenderEnd = state.viewEnd;
          this.lastStreamDivision = state.division;
          drawStreamFrame(state);
        } else {
          updateLegendReadouts(state);
        }
        store.notifyDocks("live");
        const now = performance.now();
        if (now - this.lastTableUpdate >= 150) {
          this.lastTableUpdate = now;
          if (store.activeDrawer.peek() === "derived") store.bumpDerived();
        }
        return true;
      },
      runQuery: () => this.executeQuery(),
      applyLayout: () => {
        resizeAllTracks(state);
        store.notifyDocks("view");
        store.syncCapsule();
      },
      redrawWaveforms: () => applyCachedWaveforms(state),
      redrawOverlays: () => redrawAllOverlays(state),
      updateReadouts: () => updateLegendReadouts(state),
      updateInspector: () => {
        updateCursorInspector(state);
        store.notifyDocks("cursors");
        if (store.activeDrawer.peek() === "derived") store.bumpDerived();
        store.syncCapsule();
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
  }

  resetStreamRenderEnd = () => {
    this.lastStreamRenderEnd = -Infinity;
  };

  private notifyViewChanged() {
    this.store.notifyDocks("view");
    if (this.store.activeDrawer.peek() === "derived") this.store.bumpDerived();
    this.store.syncCapsule();
  }

  async loadSeries(): Promise<void> {
    const { client, state } = this.store;
    if (state.offlineView) return;
    this.lastStreamRenderEnd = -Infinity;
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
    await client
      .call<{ signals: RttSignalInfo[] }>("rtt.signals")
      .then((r) => {
        state.rttSignals = r.signals ?? [];
        this.store.bumpUi();
      })
      .catch(() => {});
    this.store.rebuild();
    if (liveIds.length > 0) this.scheduler.invalidate("query");
  }

  async executeQuery(): Promise<void> {
    const { client, state } = this.store;
    state.querying = true;
    try {
      const ids = queryableIds(state);
      const hasOffline = state.tracks.some((tr) =>
        tr.members.some((m) => state.streamBuffer.hasTrace(m.seriesId)),
      );
      const plotCssWidth = state.tracks[0]?.plot.bbox.width
        ? Math.round(state.tracks[0].plot.bbox.width / (devicePixelRatio || 1))
        : 0;
      if (ids.length === 0 && hasOffline && plotCssWidth > 0) {
        drawStreamFrame(state);
        return this.notifyViewChanged();
      }
      if (ids.length === 0 || plotCssWidth <= 0) return drawOverview(state);

      const offlineViewId = state.offlineView?.viewId;
      const viewEpoch = state.viewEpoch;
      const span = spanSeconds(state.division);
      const rawEnd = state.followLive ? nowSeconds(state) - FOLLOW_LAG_S : state.viewEnd;
      if (
        offlineViewId === undefined &&
        state.streamBuffer.canServe(ids, rawEnd - span, state.historyStart)
      ) {
        if (state.followLive) state.viewEnd = rawEnd;
        this.lastStreamRenderEnd = state.viewEnd;
        this.lastStreamDivision = state.division;
        drawStreamFrame(state);
        return this.notifyViewChanged();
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
      if (state.viewEpoch !== viewEpoch || state.offlineView?.viewId !== offlineViewId) return;
      drawQueryResult(state, result, ids, viewRangeOverride);
      this.notifyViewChanged();
    } catch {
      // Reconnecting
    } finally {
      state.querying = false;
    }
  }

  markMotion = () => {
    this.store.state.interactingUntil = performance.now() + 140;
    if (this.settleTimer !== undefined) window.clearTimeout(this.settleTimer);
    this.settleTimer = window.setTimeout(() => {
      this.settleTimer = undefined;
      if (!this.store.state.followLive) this.scheduler.invalidate("query");
    }, 150);
  };

  requestRefresh = () => {
    this.lastStreamRenderEnd = -Infinity;
    this.markMotion();
    this.scheduler.invalidate("query", "overlays");
  };

  async refresh(): Promise<void> {
    const { state } = this.store;
    this.lastStreamRenderEnd = -Infinity;
    this.markMotion();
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
      this.lastStreamRenderEnd = state.viewEnd;
      this.lastStreamDivision = state.division;
      drawStreamFrame(state);
      this.notifyViewChanged();
      return this.scheduler.wake();
    }
    if (!this.scheduler.isQueryInFlight()) {
      await this.executeQuery();
      this.scheduler.wake();
    } else {
      this.scheduler.invalidate("query", "overlays");
    }
  }
}
