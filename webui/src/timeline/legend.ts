import type { SeriesInfo } from "../client";
import { getLocale, t } from "../i18n";
import type { DerivedOverlayState } from "./derivedView";
import { byId, el } from "./dom";
import { formatNumber, formatSeconds, lastValueFromColumns } from "./math";
import { seriesKind } from "./seriesSource";
import {
  colorOf,
  isSeriesVisible,
  type LegendSignalDom,
  legendReadoutTime,
  type TimelineState,
  toHexColor,
  valueAt,
} from "./state";

export interface LegendCallbacks {
  onSelectSignal: (item: SeriesInfo, trackName: string) => void;
  onToggleVisible: (item: SeriesInfo) => void;
  onChangeColor: (item: SeriesInfo, color: string) => void;
  onToggleSolo: (item: SeriesInfo) => void;
  onRemoveSignal: (item: SeriesInfo) => void;
  onToggleAutoY: (trackName: string) => void;
  onManualYRange: (trackName: string, min: number, max: number) => void;
  onToggleCollapse: (trackName: string) => void;
  onMoveSeriesToTrack: (seriesId: number, targetTrack: string | null) => void;
  onPlotRttSignal: (signalName: string, targetTrack: string | null) => void;
  onRemoveRttSeries: (seriesId: number) => void;
  onContextMenuSignal: (event: MouseEvent, trackName: string, signal: SeriesInfo) => void;
  onDragStateChange: (active: boolean) => void;
}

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

export function renderTrackLegendHeader(
  legendEl: HTMLElement,
  trackName: string,
  state: TimelineState,
  callbacks: LegendCallbacks,
  uniformBadge: { label: string; title: string; modeCls: string } | null = null,
): {
  yAutoBtn: HTMLButtonElement;
  yRangeWrap: HTMLElement;
  yMinInput: HTMLInputElement;
  yMaxInput: HTMLInputElement;
} {
  const yCfg = state.groupYScales.get(trackName) ?? {
    auto: true,
    min: -1,
    max: 1,
    collapsed: false,
  };
  const yAutoBtn = el("button", {
    type: "button",
    cls: "mini-btn",
    title: t("tl.track.autoYTitle"),
    text: t(yCfg.auto ? "tl.track.autoY" : "tl.track.lockY"),
    ariaPressed: !yCfg.auto,
    onclick: (e) => {
      e.stopPropagation();
      callbacks.onToggleAutoY(trackName);
    },
  });
  const head = el(
    "div",
    { cls: "track-legend-header" },
    el("button", {
      type: "button",
      cls: "mini-btn track-collapse-btn",
      title: t("tl.track.collapseTitle"),
      text: yCfg.collapsed ? "▸" : "▾",
      onclick: (e) => {
        e.stopPropagation();
        callbacks.onToggleCollapse(trackName);
      },
    }),
    el("span", { cls: "track-title", text: trackName, title: trackName }),
    uniformBadge &&
      el("span", {
        cls: `source-badge ${uniformBadge.modeCls} track-rate-badge`,
        text: uniformBadge.label,
        title: uniformBadge.title,
      }),
    yAutoBtn,
  );

  const commit = () => {
    const lo = Number(yMinInput.value);
    const hi = Number(yMaxInput.value);
    if (Number.isFinite(lo) && Number.isFinite(hi) && hi > lo) {
      callbacks.onManualYRange(trackName, lo, hi);
    }
  };
  const yMinInput = el("input", {
    type: "number",
    step: "any",
    title: t("tl.track.yMinTitle"),
    value: formatNumber(yCfg.min, 4),
    onchange: commit,
  });
  const yMaxInput = el("input", {
    type: "number",
    step: "any",
    title: t("tl.track.yMaxTitle"),
    value: formatNumber(yCfg.max, 4),
    onchange: commit,
  });
  const yRangeWrap = el(
    "div",
    { cls: "track-y-range", hidden: yCfg.auto },
    yMinInput,
    el("span", { text: ".." }),
    yMaxInput,
  );
  legendEl.append(head, yRangeWrap);
  return { yAutoBtn, yRangeWrap, yMinInput, yMaxInput };
}

export function renderTrackLegendSignals(
  legendEl: HTMLElement,
  trackName: string,
  members: SeriesInfo[],
  state: TimelineState,
  callbacks: LegendCallbacks,
  hideUniformBadges = false,
): {
  legendSignals: Map<number, LegendSignalDom>;
  legendValues: Map<number, HTMLElement>;
  legendCards: Map<number, HTMLElement>;
} {
  const list = el("div", { cls: "track-signal-list" });
  const legendSignals = new Map<number, LegendSignalDom>();
  const legendValues = new Map<number, HTMLElement>();
  const legendCards = new Map<number, HTMLElement>();
  const filter = state.seriesFilter.trim().toLowerCase();

  for (const item of members) {
    const color = colorOf(state, item);
    const visible = isSeriesVisible(state, item);
    const offlineQueued = isOfflineQueuedSeries(item);
    const hasRealError = Boolean(item.error) && !offlineQueued;
    const filteredOut =
      Boolean(filter) &&
      !`${item.name} ${item.root} ${item.group ?? ""} ${item.actualMode}`
        .toLowerCase()
        .includes(filter);

    const visToggle = el("input", {
      type: "checkbox",
      checked: visible,
      title: t("tl.legend.visTitle"),
      onclick: (e) => e.stopPropagation(),
      onchange: () => callbacks.onToggleVisible(item),
    });
    visToggle.style.accentColor = color;

    const swatch = el("input", {
      type: "color",
      cls: "legend-swatch",
      value: toHexColor(color),
      title: t("tl.legend.colorTitle"),
      onclick: (e) => e.stopPropagation(),
      onchange: () => callbacks.onChangeColor(item, swatch.value),
    });

    const { prefix, tail } = splitSignalName(item.name);
    const nameEl = el(
      "span",
      { cls: "legend-sig-name mono" },
      prefix ? el("span", { cls: "legend-sig-prefix", text: prefix }) : null,
      el("span", { cls: "legend-sig-tail", text: tail }),
    );
    const badgeInfo = describeModeBadge(item, state.derivedOverlay);
    const badge =
      !hideUniformBadges || hasRealError
        ? el("span", {
            cls: `source-badge ${badgeInfo.modeCls}`,
            text: badgeInfo.label,
            title: badgeInfo.title,
          })
        : null;
    const valEl = el("span", { cls: "legend-sig-val mono", text: "—" });
    const soloBtn = el("button", {
      type: "button",
      cls: `mini-icon-btn solo-btn${state.soloSeriesId === item.seriesId ? " active" : ""}`,
      text: "S",
      title: t("tl.legend.soloTitle"),
      onclick: (e) => {
        e.stopPropagation();
        callbacks.onToggleSolo(item);
      },
    });
    const rmBtn = el("button", {
      type: "button",
      cls: "mini-icon-btn remove-btn",
      text: "×",
      title: t("tl.legend.removeTitle"),
      onclick: (e) => {
        e.stopPropagation();
        callbacks.onRemoveSignal(item);
      },
    });

    const row = el(
      "div",
      {
        cls: [
          "legend-signal-row",
          !visible && "is-hidden",
          state.selectedSeriesId === item.seriesId && "is-selected",
          hasRealError && "is-broken",
          filteredOut && "is-filtered-out",
        ]
          .filter(Boolean)
          .join(" "),
        draggable: true,
        title: hasRealError
          ? t("tl.legend.errorTitle", { error: item.error ?? "", expr: item.root })
          : offlineQueued
            ? t("tl.legend.offlineTitle", { expr: item.root })
            : t("tl.legend.dragTitle", { expr: item.root }),
        onclick: () => callbacks.onSelectSignal(item, trackName),
      },
      visToggle,
      swatch,
      nameEl,
      badge,
      valEl,
      el("span", { cls: "legend-sig-actions" }, soloBtn, rmBtn),
    );
    row.addEventListener("contextmenu", (event) => {
      event.preventDefault();
      event.stopPropagation();
      callbacks.onSelectSignal(item, trackName);
      callbacks.onContextMenuSignal(event, trackName, item);
    });
    row.addEventListener("dragstart", (event) => {
      state.dragging = { kind: "series", seriesId: item.seriesId };
      if (event.dataTransfer) {
        event.dataTransfer.effectAllowed = "move";
        event.dataTransfer.setData("text/plain", `series:${item.seriesId}`);
      }
      callbacks.onDragStateChange(true);
    });
    row.addEventListener("dragend", () => {
      state.dragging = null;
      callbacks.onDragStateChange(false);
    });

    legendValues.set(item.seriesId, valEl);
    legendCards.set(item.seriesId, row);
    legendSignals.set(item.seriesId, {
      row,
      checkbox: visToggle,
      swatch,
      soloBtn,
      valueEl: valEl,
      lastText: "—",
    });
    list.append(row);
  }
  legendEl.append(list);
  return { legendSignals, legendValues, legendCards };
}

let cachedHoverEl: HTMLElement | null = null;
let lastHoverText = "";

export function updateLegendReadouts(state: TimelineState): void {
  if (!cachedHoverEl) cachedHoverEl = byId("hover-readout");
  const tReadout = legendReadoutTime(state);
  if (cachedHoverEl) {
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
      cachedHoverEl.textContent = text;
    }
  }

  const seriesCols = state.lastColumns?.result.series;
  for (const track of state.tracks) {
    for (const item of track.members) {
      const sigDom = track.legendSignals.get(item.seriesId);
      if (!sigDom) continue;
      const val =
        tReadout !== null
          ? valueAt(state, item, tReadout)
          : (state.streamBuffer.lastValue(item.seriesId) ??
            (seriesCols ? lastValueFromColumns(seriesCols.get(item.seriesId)) : null));
      const formatted = formatNumber(val, 6);
      if (formatted !== sigDom.lastText) {
        sigDom.lastText = formatted;
        sigDom.valueEl.textContent = formatted;
      }
    }
  }
}

let rttStructureKey = "";
const rttValueEls = new Map<string, HTMLElement>();

export function renderRttSignalsDrawer(state: TimelineState, callbacks: LegendCallbacks): void {
  const badge = byId("rtt-badge-count");
  const count = String(state.rttSignals.length);
  if (badge && badge.textContent !== count) badge.textContent = count;

  const listEl = byId("rtt-signal-list");
  if (!listEl) return;
  const locale = getLocale();
  if (state.rttSignals.length === 0) {
    const emptyKey = `__empty__|${locale}`;
    if (rttStructureKey !== emptyKey) {
      rttStructureKey = emptyKey;
      rttValueEls.clear();
      listEl.replaceChildren(el("div", { cls: "drawer-empty", text: t("tl.rtt.empty") }));
    }
    return;
  }

  const nextKey = `${locale}|${state.rttSignals.map((s) => `${s.name}:${s.seriesId ?? ""}`).join("|")}`;
  if (rttStructureKey !== nextKey) {
    rttStructureKey = nextKey;
    rttValueEls.clear();
    listEl.replaceChildren(
      ...state.rttSignals.map((sig) => {
        const valEl = el("span", {
          cls: "mono rtt-sig-val",
          text: sig.value !== null ? formatNumber(sig.value, 5) : "—",
        });
        rttValueEls.set(sig.name, valEl);
        const row = el(
          "div",
          { cls: "rtt-sig-row", draggable: true, title: t("tl.rtt.dragTitle") },
          el("span", { cls: "mono rtt-sig-name", text: sig.name }),
          valEl,
          el("button", {
            type: "button",
            cls: "mini-btn",
            text: sig.seriesId === null ? t("tl.rtt.plotBtn") : t("rtt.removeTimeline"),
            onclick: () =>
              sig.seriesId === null
                ? callbacks.onPlotRttSignal(sig.name, null)
                : callbacks.onRemoveRttSeries(sig.seriesId),
          }),
        );
        row.addEventListener("dragstart", (event) => {
          state.dragging = { kind: "rtt", signalName: sig.name };
          if (event.dataTransfer) {
            event.dataTransfer.effectAllowed = "copyMove";
            event.dataTransfer.setData("text/plain", `rtt:${sig.name}`);
          }
          callbacks.onDragStateChange(true);
        });
        row.addEventListener("dragend", () => {
          state.dragging = null;
          callbacks.onDragStateChange(false);
        });
        return row;
      }),
    );
    return;
  }

  if (byId("bottom-drawer")?.hidden || byId("drawer-rtt")?.hidden) return;
  for (const sig of state.rttSignals) {
    const valEl = rttValueEls.get(sig.name);
    if (!valEl) continue;
    const text = sig.value !== null ? formatNumber(sig.value, 5) : "—";
    if (valEl.textContent !== text) valEl.textContent = text;
  }
}
