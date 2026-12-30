/**
 * Floating canvas range-selection measurement capsule (`Ctrl+Drag` / `Cursor A..B`).
 */

import { type Signal, signal } from "@preact/signals";
import { render } from "preact";
import { useEffect, useState } from "preact/hooks";
import { t } from "../i18n";
import { formatFrequency, formatNumber, formatSeconds } from "./math";
import {
  clampCapsulePosition,
  computeLocalRangeStats,
  onRangeStatsUpdated,
  scheduleBackendRangeStats,
} from "./rangeStats";
import { isQueryableServerSeries } from "./seriesSource";
import { colorOf, isSeriesVisible, type TimelineState } from "./state";

export interface SelectionCapsuleActions {
  onZoom(t0: number, t1: number): void;
  onFftRange(seriesId: number, t0: number, t1: number): void;
  onPinRange(t0: number, t1: number): void;
  onExportRange(): void;
  onDismiss(): void;
}

export interface SelectionCapsuleController {
  sync(): void;
  reveal(trackName?: string | null): void;
  dismiss(): void;
  isOpen(): boolean;
  setFftAvailable(enabled: boolean): void;
  dispose(): void;
}

interface CapsuleSignals {
  tick: Signal<number>;
  dismissedKey: Signal<string>;
  preferredTrack: Signal<string | null>;
  fftAvailable: Signal<boolean>;
}

function rangeKeyOf(a: number | null, b: number | null): string {
  if (a === null || b === null) return "";
  const lo = Math.min(a, b);
  const hi = Math.max(a, b);
  return hi - lo <= 1e-9 ? "" : `${lo.toFixed(6)}..${hi.toFixed(6)}`;
}

function SelectionCapsuleView({
  state,
  actions,
  signals,
  workspaceEl,
}: {
  state: TimelineState;
  actions: SelectionCapsuleActions;
  signals: CapsuleSignals;
  workspaceEl: HTMLElement;
}) {
  void signals.tick.value;
  const dismissedKey = signals.dismissedKey.value;
  const preferredTrack = signals.preferredTrack.value;
  const fftAvailable = signals.fftAvailable.value;
  const [pickedSeriesId, setPickedSeriesId] = useState<number | null>(null);

  useEffect(() => onRangeStatsUpdated(() => void signals.tick.value++), [signals]);

  const key = rangeKeyOf(state.cursorA, state.cursorB);
  if (!key || key === dismissedKey || state.tracks.length === 0) return null;

  const t0 = Math.min(state.cursorA!, state.cursorB!);
  const t1 = Math.max(state.cursorA!, state.cursorB!);
  const dt = t1 - t0;
  const visibleSeries = state.series.filter((s) => isSeriesVisible(state, s));
  if (visibleSeries.length === 0) return null;

  scheduleBackendRangeStats(
    state,
    visibleSeries.filter(isQueryableServerSeries).map((s) => s.seriesId),
  );

  const track =
    (preferredTrack ? state.tracks.find((tr) => tr.name === preferredTrack) : undefined) ??
    (state.selectedTrack
      ? state.tracks.find((tr) => tr.name === state.selectedTrack)
      : undefined) ??
    state.tracks[0];
  if (!track) return null;

  const activeSeries =
    (pickedSeriesId !== null
      ? visibleSeries.find((s) => s.seriesId === pickedSeriesId)
      : undefined) ??
    (state.selectedSeriesId !== null
      ? visibleSeries.find((s) => s.seriesId === state.selectedSeriesId)
      : undefined) ??
    track.members.find((s) => isSeriesVisible(state, s)) ??
    visibleSeries[0];

  const stat =
    state.cursorRangeStats.get(activeSeries.seriesId) ??
    computeLocalRangeStats(state, activeSeries.seriesId, t0, t1);
  const warnNonuniform = Boolean(
    state.cursorRangeStats.get(activeSeries.seriesId)?.nonuniformWarning,
  );

  const wsRect = workspaceEl.getBoundingClientRect();
  const overRect = track.plot.over.getBoundingClientRect();
  if (wsRect.width <= 0 || overRect.width <= 0) return null;

  const px0 = track.plot.valToPos(t0, "x", false);
  const px1 = track.plot.valToPos(t1, "x", false);
  const visLeft = Math.max(0, Math.min(overRect.width, Math.min(px0, px1)));
  const visRight = Math.max(0, Math.min(overRect.width, Math.max(px0, px1)));
  const estWidth = Math.min(430, Math.max(260, wsRect.width - 16));
  const pos = clampCapsulePosition(
    overRect.left - wsRect.left + (visLeft + visRight) * 0.5,
    Math.max(12, overRect.top - wsRect.top + 8),
    estWidth,
    64,
    wsRect.width,
    wsRect.height,
  );

  const metrics: ReadonlyArray<[string, string, string?]> = [
    ["Δt", formatSeconds(dt)],
    ["1/Δt", formatFrequency(dt)],
    ["Min", formatNumber(stat?.min ?? null, 4)],
    ["Max", formatNumber(stat?.max ?? null, 4)],
    [
      "RMS",
      `${formatNumber(stat?.rms ?? null, 4)}${warnNonuniform ? " ⚠" : ""}`,
      warnNonuniform ? t("tl.cursor.nonuniformWarn") : undefined,
    ],
    ["P-P", formatNumber(stat?.p2p ?? null, 4)],
  ];

  return (
    <section
      id="selection-capsule"
      class="selection-capsule"
      aria-label={t("tl.capsule.aria")}
      style={{ left: `${pos.left}px`, top: `${pos.top}px`, maxWidth: `${estWidth}px` }}
    >
      <div class="selection-capsule-metrics">
        <span class="selection-capsule-dot" style={{ background: colorOf(state, activeSeries) }} />
        {visibleSeries.length > 1 ? (
          <select
            class="selection-capsule-select mono"
            value={String(activeSeries.seriesId)}
            title={t("tl.capsule.signalTitle")}
            onChange={(e) => setPickedSeriesId(Number((e.target as HTMLSelectElement).value))}
          >
            {visibleSeries.map((s) => (
              <option key={s.seriesId} value={String(s.seriesId)}>
                {s.name}
              </option>
            ))}
          </select>
        ) : (
          <span class="selection-capsule-name mono">{activeSeries.name}</span>
        )}
        {metrics.map(([k, v, title]) => (
          <span key={k} class="selection-metric mono" title={title}>
            <span class="selection-metric-k">{k}</span>
            <span>{v}</span>
          </span>
        ))}
      </div>

      <div class="selection-capsule-actions">
        <button
          type="button"
          class="mini-btn btn-primary"
          onClick={() => actions.onZoom(t0, t1)}
          title={t("tl.capsule.zoomTitle")}
        >
          {t("tl.capsule.zoom")}
        </button>
        {fftAvailable && (
          <button
            type="button"
            class="mini-btn"
            onClick={() => actions.onFftRange(activeSeries.seriesId, t0, t1)}
            title={t("tl.capsule.fftTitle")}
          >
            {t("tl.capsule.fft")}
          </button>
        )}
        <button
          type="button"
          class="mini-btn"
          onClick={() => actions.onPinRange(t0, t1)}
          title={t("tl.capsule.pinTitle")}
        >
          {t("tl.capsule.pin")}
        </button>
        <button
          type="button"
          class="mini-btn"
          onClick={actions.onExportRange}
          title={t("tl.capsule.csvTitle")}
        >
          {t("tl.capsule.csv")}
        </button>
        <span class="spacer" />
        <button
          type="button"
          class="mini-btn icon-only-mini"
          title={t("common.dismiss")}
          aria-label={t("common.dismiss")}
          onClick={() => {
            signals.dismissedKey.value = key;
            actions.onDismiss();
          }}
        >
          ×
        </button>
      </div>
    </section>
  );
}

export function mountSelectionCapsule(
  workspaceEl: HTMLElement | null,
  state: TimelineState,
  actions: SelectionCapsuleActions,
): SelectionCapsuleController {
  const signals: CapsuleSignals = {
    tick: signal(0),
    dismissedKey: signal(""),
    preferredTrack: signal<string | null>(null),
    fftAvailable: signal(true),
  };
  let host: HTMLDivElement | null = null;
  if (workspaceEl) {
    host = Object.assign(document.createElement("div"), { className: "selection-capsule-host" });
    workspaceEl.append(host);
    render(
      <SelectionCapsuleView
        state={state}
        actions={actions}
        signals={signals}
        workspaceEl={workspaceEl}
      />,
      host,
    );
  }
  return {
    sync() {
      if (!rangeKeyOf(state.cursorA, state.cursorB) && signals.dismissedKey.peek() !== "") {
        signals.dismissedKey.value = "";
      }
      signals.tick.value++;
    },
    reveal(trackName = null) {
      signals.dismissedKey.value = "";
      if (trackName !== null) signals.preferredTrack.value = trackName;
      signals.tick.value++;
    },
    dismiss() {
      signals.dismissedKey.value = rangeKeyOf(state.cursorA, state.cursorB) || "__dismissed__";
      signals.tick.value++;
    },
    isOpen() {
      const key = rangeKeyOf(state.cursorA, state.cursorB);
      return Boolean(key && key !== signals.dismissedKey.peek() && state.tracks.length > 0);
    },
    setFftAvailable(enabled) {
      signals.fftAvailable.value = enabled;
    },
    dispose() {
      if (host) {
        render(null, host);
        host.remove();
        host = null;
      }
    },
  };
}
