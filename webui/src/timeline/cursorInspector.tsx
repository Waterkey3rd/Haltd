/**
 * Declarative Preact Cursor S / A / B Inspector pane and measure readout helper.
 */

import type { Client } from "../client";
import { t } from "../i18n";
import { SimpleTable } from "../kit/ui";
import { formatFrequency, formatNumber, formatSeconds } from "./math";
import { pinCursors } from "./planDraft";
import { bindRangeStatsClient, scheduleBackendRangeStats } from "./rangeStats";
import { isSeriesVisible, type TimelineState, valueAt } from "./state";
import type { TimelineStore } from "./store";

let inspectorSink: ((measureText: string) => void) | null = null;

export function bindCursorInspectorSink(
  client: Client,
  onUpdate: (measureText: string) => void,
): void {
  bindRangeStatsClient(client);
  inspectorSink = onUpdate;
}

const fmtSec = (v: number | null) => (v !== null ? `${v.toFixed(4)} s` : "—");

export function formatMeasureSummary(state: TimelineState): string {
  const visible = state.series.filter((item) => isSeriesVisible(state, item));
  if (state.cursorA !== null && state.cursorB !== null) {
    const dt = state.cursorB - state.cursorA;
    let text = `Δt = ${formatSeconds(dt)} (${formatFrequency(dt)})`;
    const first = visible[0];
    if (first) {
      const a = valueAt(state, first, state.cursorA);
      const b = valueAt(state, first, state.cursorB);
      if (a !== null && b !== null) text += `  Δ${first.name} = ${(b - a).toPrecision(5)}`;
    }
    return text;
  }
  if (state.cursorA !== null) return t("tl.cursor.pressB", { a: state.cursorA.toFixed(4) });
  if (state.sampleCursor !== null) return `Sample S = ${state.sampleCursor.toFixed(4)} s`;
  return t("tl.status.measureHint");
}

export function updateCursorInspector(state: TimelineState): void {
  const text = formatMeasureSummary(state);
  if (state.cursorA !== null && state.cursorB !== null) {
    const ids = state.series
      .filter((s) => isSeriesVisible(state, s) && s.actualMode !== "none")
      .map((s) => s.seriesId);
    scheduleBackendRangeStats(state, ids, () => inspectorSink?.(formatMeasureSummary(state)));
  }
  inspectorSink?.(text);
}

export function CursorInspectorPane({ store }: { store: TimelineStore }) {
  void store.cursorInspectorTick.value;
  void store.uiRev.value;
  void store.localeTick.value;
  const { state } = store;
  const visible = state.series.filter((item) => isSeriesVisible(state, item));
  const hasAB = state.cursorA !== null && state.cursorB !== null;
  const hasAny =
    state.cursorA !== null ||
    state.cursorB !== null ||
    state.sampleCursor !== null ||
    state.pins.length > 0;
  const dt = hasAB ? state.cursorB! - state.cursorA! : 0;
  const chips: ReadonlyArray<[string, string, string]> = [
    ["cursor-s", "S", fmtSec(state.sampleCursor)],
    ["cursor-a", "A", fmtSec(state.cursorA)],
    ["cursor-b", "B", fmtSec(state.cursorB)],
    ["", "Δt", hasAB ? formatSeconds(dt) : "—"],
    ["", "1/Δt", hasAB ? formatFrequency(dt) : "—"],
    ...state.pins.map((pin): [string, string, string] => [
      "cursor-pin",
      pin.label,
      `${pin.t.toFixed(4)} s`,
    ]),
  ];

  return (
    <>
      <div class="ui-row cursor-toolbar">
        {chips.map(([cls, lbl, val], idx) => (
          <div key={`${lbl}-${idx}`} class={`cursor-chip mono${cls ? ` ${cls}` : ""}`}>
            <span class="chip-label">{lbl}</span>
            <span class="chip-val">{val}</span>
          </div>
        ))}
        <span class="spacer" />
        {state.previewRunId && (
          <button
            type="button"
            id="preview-pin"
            class="mini-btn"
            onClick={() => void pinCursors(store.client, state)}
          >
            {t("tl.preview.pin")}
          </button>
        )}
        {hasAB && (
          <button
            type="button"
            id="cursor-zoom"
            class="mini-btn"
            onClick={() => store.seriesActions.zoomToRange(state.cursorA!, state.cursorB!)}
          >
            {t("tl.cursor.zoom")}
          </button>
        )}
        {(state.cursorA !== null || state.cursorB !== null || state.sampleCursor !== null) && (
          <button
            type="button"
            id="cursor-clear"
            class="mini-btn"
            onClick={() => store.seriesActions.clearCursors()}
          >
            {t("tl.cursor.clear")}
          </button>
        )}
      </div>

      <div id="cursor-table-wrap">
        <SimpleTable
          class="mono cursor-table"
          cols={[
            { label: t("tl.cursor.signal") },
            ...["S", "A", "B", "ΔV (B−A)", "dV/dt"].map((label) => ({ label, class: "num" })),
            ...(hasAB
              ? ["Min", "Max", "Avg", "RMS", "P-P"].map((label) => ({ label, class: "num" }))
              : []),
            ...state.pins.map((pin) => ({
              label: `${pin.label} (${pin.t.toFixed(3)}s)`,
              class: "num",
            })),
          ]}
          rows={
            hasAny
              ? visible.map((item) => {
                  const vs =
                    state.sampleCursor !== null ? valueAt(state, item, state.sampleCursor) : null;
                  const va = state.cursorA !== null ? valueAt(state, item, state.cursorA) : null;
                  const vb = state.cursorB !== null ? valueAt(state, item, state.cursorB) : null;
                  const dv = va !== null && vb !== null ? vb - va : null;
                  const slope = dv !== null && Math.abs(dt) > 1e-12 ? dv / dt : null;
                  const st = hasAB ? state.cursorRangeStats.get(item.seriesId) : undefined;
                  const warn = st?.nonuniformWarning ? " ⚠" : "";
                  const warnTip = st?.nonuniformWarning ? t("tl.cursor.nonuniformWarn") : undefined;
                  return (
                    <tr key={item.seriesId}>
                      <td title={item.name}>{item.name}</td>
                      <td class="num">{formatNumber(vs, 5)}</td>
                      <td class="num">{formatNumber(va, 5)}</td>
                      <td class="num">{formatNumber(vb, 5)}</td>
                      <td class="num">{formatNumber(dv, 5)}</td>
                      <td class="num">{slope !== null ? `${formatNumber(slope, 4)}/s` : "—"}</td>
                      {hasAB && (
                        <>
                          <td class="num">{formatNumber(st?.min, 5)}</td>
                          <td class="num">{formatNumber(st?.max, 5)}</td>
                          <td class="num" title={warnTip}>
                            {st ? `${formatNumber(st.mean, 5)}${warn}` : "—"}
                          </td>
                          <td class="num" title={warnTip}>
                            {st ? `${formatNumber(st.rms, 5)}${warn}` : "—"}
                          </td>
                          <td class="num">{formatNumber(st?.p2p, 5)}</td>
                        </>
                      )}
                      {state.pins.map((pin) => (
                        <td key={pin.id} class="num">
                          {formatNumber(valueAt(state, item, pin.t), 5)}
                        </td>
                      ))}
                    </tr>
                  );
                })
              : null
          }
        />
      </div>
    </>
  );
}
