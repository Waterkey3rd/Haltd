/**
 * Declarative Preact Cursor S / A / B Inspector pane (`#drawer-cursors`) and
 * status-bar readout updater. Shares `rangeStats.ts` with `SelectionCapsule`.
 */

import { signal } from "@preact/signals";
import { render } from "preact";
import type { Client } from "../client";
import { t } from "../i18n";
import { formatFrequency, formatNumber, formatSeconds } from "./math";
import { bindRangeStatsClient, scheduleBackendRangeStats } from "./rangeStats";
import { isSeriesVisible, type TimelineState, valueAt } from "./state";

export interface CursorInspectorActions {
  onPin(): void;
  onZoom(): void;
  onClear(): void;
}

const inspectorStateSig = signal<{ state: TimelineState; tick: number } | null>(null);
let inspectorActions: CursorInspectorActions | null = null;
let mountedHost: HTMLElement | null = null;

/** Binds the RPC client and optional drawer button actions. */
export function bindCursorStatsClient(client: Client, actions?: CursorInspectorActions): void {
  bindRangeStatsClient(client);
  if (actions) inspectorActions = actions;
}

function fmtSec(v: number | null): string {
  return v !== null ? `${v.toFixed(4)} s` : "—";
}

function CursorInspectorView() {
  const snap = inspectorStateSig.value;
  if (!snap) return null;
  const { state } = snap;
  const visibleSeries = state.series.filter((item) => isSeriesVisible(state, item));
  const hasAB = state.cursorA !== null && state.cursorB !== null;
  const hasAny =
    state.cursorA !== null ||
    state.cursorB !== null ||
    state.sampleCursor !== null ||
    state.pins.length > 0;
  const dt = hasAB ? state.cursorB! - state.cursorA! : 0;

  return (
    <>
      <div class="cursor-toolbar">
        <div class="cursor-chip cursor-s">
          <span class="chip-label">S</span>
          <span class="chip-val">{fmtSec(state.sampleCursor)}</span>
        </div>
        <div class="cursor-chip cursor-a">
          <span class="chip-label">A</span>
          <span class="chip-val">{fmtSec(state.cursorA)}</span>
        </div>
        <div class="cursor-chip cursor-b">
          <span class="chip-label">B</span>
          <span class="chip-val">{fmtSec(state.cursorB)}</span>
        </div>
        <div class="cursor-chip cursor-dt">
          <span class="chip-label">Δt</span>
          <span class="chip-val">{hasAB ? formatSeconds(dt) : "—"}</span>
        </div>
        <div class="cursor-chip cursor-freq">
          <span class="chip-label">1/Δt</span>
          <span class="chip-val">{hasAB ? formatFrequency(dt) : "—"}</span>
        </div>
        <div class="cursor-pins-wrap">
          {state.pins.map((pin) => (
            <div key={pin.id} class="cursor-chip cursor-pin">
              <span class="chip-label">{pin.label}</span>
              <span class="chip-val">{pin.t.toFixed(4)} s</span>
            </div>
          ))}
        </div>
        <span class="spacer" />
        {state.previewRunId ? (
          <button
            type="button"
            id="preview-pin"
            class="mini-btn"
            onClick={() => inspectorActions?.onPin()}
          >
            {t("tl.preview.pin")}
          </button>
        ) : null}
        {hasAB ? (
          <button
            type="button"
            id="cursor-zoom"
            class="mini-btn"
            onClick={() => inspectorActions?.onZoom()}
          >
            {t("tl.cursor.zoom")}
          </button>
        ) : null}
        {state.cursorA !== null || state.cursorB !== null || state.sampleCursor !== null ? (
          <button
            type="button"
            id="cursor-clear"
            class="mini-btn"
            onClick={() => inspectorActions?.onClear()}
          >
            {t("tl.cursor.clear")}
          </button>
        ) : null}
      </div>

      <div id="cursor-table-wrap">
        <table id="cursor-table">
          <thead>
            <tr>
              <th>{t("tl.cursor.signal")}</th>
              <th>S</th>
              <th>A</th>
              <th>B</th>
              <th>ΔV (B−A)</th>
              <th>dV/dt</th>
              {hasAB ? (
                <>
                  <th title={t("tl.cursor.rangeStatsTitle")}>Min</th>
                  <th title={t("tl.cursor.rangeStatsTitle")}>Max</th>
                  <th title={t("tl.cursor.rangeStatsTitle")}>Avg</th>
                  <th title={t("tl.cursor.rangeStatsTitle")}>RMS</th>
                  <th title={t("tl.cursor.rangeStatsTitle")}>P-P</th>
                </>
              ) : null}
              {state.pins.map((pin) => (
                <th key={pin.id} title={`${pin.label} @ ${pin.t.toFixed(4)} s`}>
                  {pin.label} ({pin.t.toFixed(3)}s)
                </th>
              ))}
            </tr>
          </thead>
          <tbody>
            {hasAny
              ? visibleSeries.map((item) => {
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
                      <td>{formatNumber(vs, 5)}</td>
                      <td>{formatNumber(va, 5)}</td>
                      <td>{formatNumber(vb, 5)}</td>
                      <td>{formatNumber(dv, 5)}</td>
                      <td>{slope !== null ? `${formatNumber(slope, 4)}/s` : "—"}</td>
                      {hasAB ? (
                        <>
                          <td>{formatNumber(st?.min, 5)}</td>
                          <td>{formatNumber(st?.max, 5)}</td>
                          <td title={warnTip}>{st ? `${formatNumber(st.mean, 5)}${warn}` : "—"}</td>
                          <td title={warnTip}>{st ? `${formatNumber(st.rms, 5)}${warn}` : "—"}</td>
                          <td>{formatNumber(st?.p2p, 5)}</td>
                        </>
                      ) : null}
                      {state.pins.map((pin) => (
                        <td key={pin.id}>{formatNumber(valueAt(state, item, pin.t), 5)}</td>
                      ))}
                    </tr>
                  );
                })
              : null}
          </tbody>
        </table>
      </div>
    </>
  );
}

export function updateCursorInspector(state: TimelineState): void {
  const visibleSeries = state.series.filter((item) => isSeriesVisible(state, item));
  const output = document.getElementById("measure");
  if (output) {
    let text: string;
    if (state.cursorA !== null && state.cursorB !== null) {
      const dt = state.cursorB - state.cursorA;
      text = `Δt = ${formatSeconds(dt)} (${formatFrequency(dt)})`;
      const first = visibleSeries[0];
      if (first) {
        const a = valueAt(state, first, state.cursorA);
        const b = valueAt(state, first, state.cursorB);
        if (a !== null && b !== null) {
          text += `  Δ${first.name} = ${(b - a).toPrecision(5)}`;
        }
      }
    } else if (state.cursorA !== null) {
      text = t("tl.cursor.pressB", { a: state.cursorA.toFixed(4) });
    } else if (state.sampleCursor !== null) {
      text = `Sample S = ${state.sampleCursor.toFixed(4)} s`;
    } else {
      text = t("tl.status.measureHint");
    }
    if (output.textContent !== text) output.textContent = text;
  }

  const drawer = document.getElementById("bottom-drawer");
  const pane = document.getElementById("drawer-cursors");
  if (!drawer || drawer.hidden || !pane || pane.hidden) return;

  if (state.cursorA !== null && state.cursorB !== null) {
    const activeIds = visibleSeries.filter((s) => s.actualMode !== "none").map((s) => s.seriesId);
    scheduleBackendRangeStats(state, activeIds, () => updateCursorInspector(state));
  }

  if (mountedHost !== pane) {
    mountedHost = pane;
    render(<CursorInspectorView />, pane);
  }
  const prevTick = inspectorStateSig.peek()?.tick ?? 0;
  inspectorStateSig.value = { state, tick: prevTick + 1 };
}
