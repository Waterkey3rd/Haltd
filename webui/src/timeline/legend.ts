/**
 * Pure signal badge/name helpers and 60fps zero-VDOM legend/hover readout updater.
 * Declarative track legends and RTT drawers live in `ui/TrackWorkspace.tsx` and `ui/InspectorDock.tsx`.
 */

import type { SeriesInfo } from "../client";
import { t } from "../i18n";
import type { DerivedOverlayState } from "./derivedView";
import { getCanvasExtensionRegistry } from "./extensions/pluginAnnotations";
import { formatNumber, formatSeconds, lastValueFromColumns } from "./math";
import { seriesKind } from "./seriesSource";
import { legendReadoutTime, type TimelineState, valueAt } from "./state";

export function splitSignalName(name: string): { prefix: string; tail: string } {
  let i = name.length;
  // Walk backwards past trailing `[...]` subscripts so they stay in `tail`.
  while (i > 0 && name[i - 1] === "]") {
    let depth = 0;
    let j = i - 1;
    while (j >= 0) {
      if (name[j] === "]") depth++;
      else if (name[j] === "[" && --depth === 0) break;
      j--;
    }
    if (j <= 0) break;
    i = j;
  }
  const cut = Math.max(
    name.lastIndexOf(".", i - 1) + 1,
    name.lastIndexOf("->", i - 1) >= 0 ? name.lastIndexOf("->", i - 1) + 2 : 0,
    name.lastIndexOf("::", i - 1) >= 0 ? name.lastIndexOf("::", i - 1) + 2 : 0,
  );
  return cut > 0 && cut < name.length
    ? { prefix: name.slice(0, cut), tail: name.slice(cut) }
    : { prefix: "", tail: name };
}

export function isOfflineQueuedSeries(item: Pick<SeriesInfo, "actualMode" | "error">): boolean {
  return (
    item.actualMode === "none" &&
    (!item.error || item.error.toLowerCase().includes("no target is connected"))
  );
}

export function describeModeBadge(
  item: SeriesInfo,
  derivedOverlay?: Pick<DerivedOverlayState, "source" | "tentative"> | null,
): { label: string; title: string; modeCls: string } {
  const kind = seriesKind(item);
  if (kind === "offline-derived") {
    return { label: "RECOMPUTE", title: t("tl.badge.offlineDerived"), modeCls: "derived" };
  }
  if (kind === "draft") {
    return { label: t("tl.preview.draft"), title: t("tl.preview.ready"), modeCls: "off" };
  }
  if (kind === "live-derived") {
    return derivedOverlay?.source === "live" && derivedOverlay.tentative
      ? { label: "TENTATIVE", title: t("tl.badge.liveTentative"), modeCls: "tentative" }
      : { label: "LIVE", title: t("tl.badge.liveDerived"), modeCls: "derived" };
  }
  if (kind === "external") {
    return { label: "EXT", title: t("tl.badge.externalSource"), modeCls: "external" };
  }
  if (isOfflineQueuedSeries(item)) {
    return { label: "OFFLINE", title: t("tl.badge.offlineTitle"), modeCls: "off" };
  }
  if (item.error) return { label: "ERR", title: item.error, modeCls: "err" };
  const isProbeTimed = item.actualMode === "probe-timed";
  const mode = isProbeTimed ? "HW" : item.actualMode.toUpperCase();
  const modeCls = isProbeTimed ? "hss" : item.actualMode;
  if (!item.rateHz) return { label: mode, title: t("tl.badge.source", { mode }), modeCls };
  const rate = item.rateHz >= 1000 ? `${item.rateHz / 1000}k` : `${item.rateHz}`;
  return {
    label: `${mode} ${rate}`,
    title: t("tl.badge.sourceRate", { mode, rate: item.rateHz }),
    modeCls,
  };
}

export function uniformTrackBadge(
  members: readonly SeriesInfo[],
  derivedOverlay?: Pick<DerivedOverlayState, "source" | "tentative"> | null,
): { label: string; title: string; modeCls: string } | null {
  if (members.length === 0) return null;
  const first = describeModeBadge(members[0], derivedOverlay);
  return members.every(
    (m) =>
      (!m.error || isOfflineQueuedSeries(m)) &&
      describeModeBadge(m, derivedOverlay).label === first.label,
  )
    ? first
    : null;
}

let hoverReadoutEl: HTMLElement | null = null;
let lastHoverText = "";

export function bindHoverReadoutEl(el: HTMLElement | null): void {
  hoverReadoutEl = el;
  lastHoverText = "";
}

/** Fast-path 60fps direct textContent update for legend values and footer hover readout. */
export function updateLegendReadouts(state: TimelineState): void {
  const hoverEl =
    hoverReadoutEl ??
    (typeof document !== "undefined" ? document.getElementById("hover-readout") : null);
  const tReadout = legendReadoutTime(state);
  if (hoverEl) {
    let text = "";
    if (state.hoverTime !== null) {
      text = `Hover t = ${state.hoverTime.toFixed(4)} s`;
      if (state.sampleCursor !== null) {
        text += `  Δt = ${formatSeconds(state.hoverTime - state.sampleCursor)}`;
        const sel =
          state.selectedSeriesId !== null
            ? state.series.find((s) => s.seriesId === state.selectedSeriesId)
            : undefined;
        if (sel) {
          const vH = valueAt(state, sel, state.hoverTime);
          const vS = valueAt(state, sel, state.sampleCursor);
          if (vH !== null && vS !== null) text += `  Δ${sel.name} = ${formatNumber(vH - vS, 5)}`;
        }
      }
    } else if (state.sampleCursor !== null) {
      text = `Sample S = ${state.sampleCursor.toFixed(4)} s`;
    }
    if (text !== lastHoverText) {
      lastHoverText = text;
      hoverEl.textContent = text;
    }
  }

  const reg = getCanvasExtensionRegistry();
  const seriesCols = state.lastColumns?.result.series;
  for (const track of state.tracks) {
    const readouts = track.readouts;
    if (!readouts || readouts.size === 0) continue;
    for (const item of track.members) {
      const ref = readouts.get(item.seriesId);
      if (!ref) continue;
      const val =
        tReadout !== null
          ? valueAt(state, item, tReadout)
          : (state.streamBuffer.lastValue(item.seriesId) ??
            (seriesCols ? lastValueFromColumns(seriesCols.get(item.seriesId)) : null));
      const dec = reg?.matchSignalDecoration(item.name);
      const base =
        val !== null && dec?.precision !== undefined
          ? val.toFixed(dec.precision)
          : formatNumber(val, 6);
      const formatted = val !== null && dec?.unit ? `${base} ${dec.unit}` : base;
      if (formatted !== ref.lastText) {
        ref.lastText = formatted;
        ref.el.textContent = formatted;
      }
    }
  }
}
