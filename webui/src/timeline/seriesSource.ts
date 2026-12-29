/**
 * Single source of truth for Timeline series classification and live-follow eligibility.
 *
 * Eliminates scattered `< 0` / `>= 0` ID heuristics across query, status sync,
 * legend, series actions, presets, and plugin bridge modules.
 */

import type { SeriesInfo } from "../client";
import type { Halted, TimelineState } from "./state";

export type SeriesKind = "hardware" | "external" | "live-derived" | "offline-derived" | "draft";

/** Classify a series explicitly instead of branching on numeric ID sign conventions. */
export function seriesKind(item: Pick<SeriesInfo, "seriesId" | "actualMode">): SeriesKind {
  if (item.seriesId < 0) {
    return item.actualMode === "derived" ? "offline-derived" : "draft";
  }
  if (item.actualMode === "derived") return "live-derived";
  if (item.actualMode === "external") return "external";
  return "hardware";
}

export function isServerSeries(item: Pick<SeriesInfo, "seriesId">): boolean {
  return item.seriesId >= 0;
}

export function isOfflineDerivedSeries(item: Pick<SeriesInfo, "seriesId" | "actualMode">): boolean {
  return seriesKind(item) === "offline-derived";
}

export function isDraftSeries(item: Pick<SeriesInfo, "seriesId" | "actualMode">): boolean {
  return seriesKind(item) === "draft";
}

export function isExternalOrLiveDerived(
  item: Pick<SeriesInfo, "seriesId" | "actualMode">,
): boolean {
  const kind = seriesKind(item);
  return kind === "external" || kind === "live-derived";
}

/** True for server-backed series that can be queried via `timeline.query` / subscribed via WS. */
export function isQueryableServerSeries(
  item: Pick<SeriesInfo, "seriesId" | "actualMode">,
): boolean {
  return isServerSeries(item) && item.actualMode !== "none";
}

export function hasExternalLiveSource(state: Pick<TimelineState, "series">): boolean {
  return state.series.some(isExternalOrLiveDerived);
}

function targetHalted(halts: readonly Halted[]): boolean {
  return halts.length > 0 && halts[halts.length - 1].to === null;
}

/** Unified eligibility check for whether live follow should continue advancing. */
export function canFollowLiveTarget(
  state: Pick<
    TimelineState,
    "lastConnectedTarget" | "sampleRateHz" | "halts" | "tracks" | "series" | "offlineView"
  >,
): boolean {
  if (state.offlineView) return false;
  if (state.tracks.length === 0) return false;
  if (hasExternalLiveSource(state)) return true;
  return (
    state.lastConnectedTarget &&
    state.sampleRateHz > 0 &&
    !targetHalted(state.halts) &&
    state.series.some(
      (s) =>
        !(s.seriesId < 0) &&
        s.actualMode !== "off" &&
        s.actualMode !== "none" &&
        s.actualMode !== "playback",
    )
  );
}

/**
 * Shared disconnect guard used by status sync and WS event handlers.
 * Probe disconnect stops live follow ONLY when no probe-free external/live-derived source is active.
 */
export function shouldStopFollowOnDisconnect(
  state: Pick<TimelineState, "series" | "followLive">,
): boolean {
  return state.followLive && !hasExternalLiveSource(state);
}
