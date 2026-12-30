/**
 * Floating canvas range-selection measurement capsule (`Ctrl+Drag` / `Cursor A..B`).
 */

import type { RefObject } from "preact";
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
import { colorOf, isSeriesVisible } from "./state";
import type { TimelineStore } from "./store";

const rangeKeyOf = (a: number | null, b: number | null) =>
  a !== null && b !== null && Math.abs(b - a) > 1e-9
    ? `${Math.min(a, b).toFixed(6)}..${Math.max(a, b).toFixed(6)}`
    : "";

export function SelectionCapsule({
  store,
  workspaceRef,
}: {
  store: TimelineStore;
  workspaceRef: RefObject<HTMLElement | null>;
}) {
  void store.capsuleTick.value;
  void store.uiRev.value;
  void store.localeTick.value;
  void store.registry.version.value;
  const dismissedKey = store.capsuleDismissedKey.value;
  const preferredTrack = store.capsulePreferredTrack.value;
  const fftAvailable = store.fftEnabled.value;
  const [pickedSeriesId, setPickedSeriesId] = useState<number | null>(null);

  useEffect(
    () =>
      onRangeStatsUpdated(() => {
        store.capsuleTick.value = store.capsuleTick.peek() + 1;
      }),
    [store],
  );

  const { state } = store;
  const workspaceEl = workspaceRef.current;
  const key = rangeKeyOf(state.cursorA, state.cursorB);
  if (!workspaceEl || !key || key === dismissedKey || !state.tracks.length) return null;

  const t0 = Math.min(state.cursorA!, state.cursorB!);
  const t1 = Math.max(state.cursorA!, state.cursorB!);
  const dt = t1 - t0;
  const visible = state.series.filter((s) => isSeriesVisible(state, s));
  if (!visible.length) return null;

  scheduleBackendRangeStats(
    state,
    visible.filter(isQueryableServerSeries).map((s) => s.seriesId),
  );

  const track =
    (preferredTrack ? state.tracks.find((tr) => tr.name === preferredTrack) : undefined) ??
    (state.selectedTrack
      ? state.tracks.find((tr) => tr.name === state.selectedTrack)
      : undefined) ??
    state.tracks[0];
  if (!track) return null;

  const active =
    (pickedSeriesId !== null ? visible.find((s) => s.seriesId === pickedSeriesId) : undefined) ??
    (state.selectedSeriesId !== null
      ? visible.find((s) => s.seriesId === state.selectedSeriesId)
      : undefined) ??
    track.members.find((s) => isSeriesVisible(state, s)) ??
    visible[0];

  const stat =
    state.cursorRangeStats.get(active.seriesId) ??
    computeLocalRangeStats(state, active.seriesId, t0, t1);
  const warnNonuniform = Boolean(state.cursorRangeStats.get(active.seriesId)?.nonuniformWarning);
  const wsRect = workspaceEl.getBoundingClientRect();
  const overRect = track.plot.over.getBoundingClientRect();
  if (wsRect.width <= 0 || overRect.width <= 0) return null;

  const px0 = track.plot.valToPos(t0, "x", false);
  const px1 = track.plot.valToPos(t1, "x", false);
  const visL = Math.max(0, Math.min(overRect.width, Math.min(px0, px1)));
  const visR = Math.max(0, Math.min(overRect.width, Math.max(px0, px1)));
  const estW = Math.min(460, Math.max(260, wsRect.width - 16));
  const pos = clampCapsulePosition(
    overRect.left - wsRect.left + (visL + visR) * 0.5,
    Math.max(12, overRect.top - wsRect.top + 8),
    estW,
    64,
    wsRect.width,
    wsRect.height,
  );

  const rangeCtx = {
    t0Sec: t0,
    t1Sec: t1,
    seriesId: active.seriesId,
    seriesName: active.name,
    trackName: track.name,
  };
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
    <div class="selection-capsule-host">
      <section
        id="selection-capsule"
        class="ui-col selection-capsule"
        aria-label={t("tl.capsule.aria")}
        style={{ left: `${pos.left}px`, top: `${pos.top}px`, maxWidth: `${estW}px` }}
      >
        <div class="ui-row" style="flex-wrap:wrap">
          <span class="selection-capsule-dot" style={{ background: colorOf(state, active) }} />
          {visible.length > 1 ? (
            <select
              class="selection-capsule-select mono"
              value={String(active.seriesId)}
              title={t("tl.capsule.signalTitle")}
              onChange={(e) => setPickedSeriesId(Number((e.target as HTMLSelectElement).value))}
            >
              {visible.map((s) => (
                <option key={s.seriesId} value={String(s.seriesId)}>
                  {s.name}
                </option>
              ))}
            </select>
          ) : (
            <span class="trunc mono selection-capsule-name">{active.name}</span>
          )}
          {metrics.map(([k, v, title]) => (
            <span key={k} class="selection-metric mono" title={title}>
              <span class="muted">{k}</span>
              <span>{v}</span>
            </span>
          ))}
        </div>

        <div class="ui-row" style="gap:4px">
          <button
            type="button"
            class="mini-btn btn-primary"
            title={t("tl.capsule.zoomTitle")}
            onClick={() => {
              store.seriesActions.zoomToRange(t0, t1);
              store.syncCapsule();
            }}
          >
            {t("tl.capsule.zoom")}
          </button>
          {fftAvailable && (
            <button
              type="button"
              class="mini-btn"
              title={t("tl.capsule.fftTitle")}
              onClick={() => store.openFftRange(active.seriesId)}
            >
              {t("tl.capsule.fft")}
            </button>
          )}
          <button
            type="button"
            class="mini-btn"
            title={t("tl.capsule.pinTitle")}
            onClick={() => store.pinSelectionRange(t0, t1)}
          >
            {t("tl.capsule.pin")}
          </button>
          <button
            type="button"
            class="mini-btn"
            title={t("tl.capsule.csvTitle")}
            onClick={() => store.openPopover("export", { exportRange: "cursors" })}
          >
            {t("tl.capsule.csv")}
          </button>
          {store.registry.getCapsuleActions(rangeCtx).map((act) => (
            <button
              key={act.id}
              type="button"
              class={`mini-btn${act.primary ? " btn-primary" : ""}`}
              title={act.tooltip?.()}
              onClick={() => void act.run(rangeCtx)}
            >
              {act.label()}
            </button>
          ))}
          <span class="spacer" />
          <button
            type="button"
            class="mini-btn icon-only-mini"
            title={t("common.dismiss")}
            aria-label={t("common.dismiss")}
            onClick={() => store.dismissCapsule()}
          >
            ×
          </button>
        </div>
      </section>
    </div>
  );
}
