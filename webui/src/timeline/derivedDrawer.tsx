/**
 * Declarative Preact bottom-drawer renderer for derived `Span`, virtualized
 * `Table`, and `DiagnosticCard` views synchronized with Timeline cursors.
 */

import { signal } from "@preact/signals";
import { render } from "preact";
import { useEffect, useMemo, useRef, useState } from "preact/hooks";
import type { Client } from "../client";
import { t } from "../i18n";
import { DERIVED_ROW_HEIGHT, tableWindow } from "./derivedTable";
import {
  clearOfflineDerivedFromTimeline,
  type DerivedTableView,
  nearestTableRowIndex,
} from "./derivedView";
import { formatSeconds, spanSeconds } from "./math";
import { openSandboxedPluginDialog, type PluginUiEntry } from "./pluginHost";
import type { TimelineState } from "./state";

export type { PluginUiEntry };

export interface DerivedDrawerCallbacks {
  jumpToTime(tSec: number): void;
  focusSpan(startSec: number, endSec: number): void;
  onCleared(): void;
}

/** Key tables by `(source, table.id)` so attaching/detaching another live operator
 * preserves scroll, filter, and collapse state on unchanged operators' tables. */
export function tableKey(source: string, id: string): string {
  return JSON.stringify([source, id]);
}

interface DerivedDrawerSnapshot {
  state: TimelineState;
  callbacks: DerivedDrawerCallbacks;
  client?: Client;
  pluginPanels: readonly PluginUiEntry[];
  cursorSec: number | null;
  viewStart: number;
  viewEnd: number;
}

const drawerSig = signal<DerivedDrawerSnapshot | null>(null);
const mountedHosts = new WeakSet<HTMLElement>();

function DerivedTableSection(props: {
  model: DerivedTableView;
  cursorSec: number | null;
  viewStart: number;
  viewEnd: number;
  jump: (tSec: number) => void;
}) {
  const { model, cursorSec, viewStart, viewEnd, jump } = props;
  const [visibleOnly, setVisibleOnly] = useState(false);
  const [scrollTop, setScrollTop] = useState(0);
  const wrapRef = useRef<HTMLDivElement>(null);
  const prevCursorRef = useRef<number | null>(null);

  const rows = useMemo(
    () =>
      visibleOnly
        ? model.rows.filter((row) => row.tSec >= viewStart && row.tSec <= viewEnd)
        : model.rows,
    [model.rows, visibleOnly, viewStart, viewEnd],
  );

  const selectedIdx = useMemo(() => nearestTableRowIndex(rows, cursorSec), [rows, cursorSec]);

  useEffect(() => {
    if (cursorSec !== prevCursorRef.current) {
      prevCursorRef.current = cursorSec;
      if (selectedIdx >= 0 && wrapRef.current) {
        const nextTop = Math.max(0, (selectedIdx - 3) * DERIVED_ROW_HEIGHT);
        wrapRef.current.scrollTop = nextTop;
        setScrollTop(nextTop);
      }
    }
  }, [cursorSec, selectedIdx]);

  const clampedTop = Math.min(scrollTop, Math.max(0, rows.length - 1) * DERIVED_ROW_HEIGHT);
  const { start, end, above, below } = tableWindow(rows.length, clampedTop);
  const rowTitle = t("tl.derived.jumpRowTitle");

  return (
    <details class="derived-table-section" open>
      <summary>
        {model.name} ({rows.length})
      </summary>
      <label>
        <input
          type="checkbox"
          checked={visibleOnly}
          onChange={(e) => {
            setVisibleOnly((e.target as HTMLInputElement).checked);
            setScrollTop(0);
            if (wrapRef.current) wrapRef.current.scrollTop = 0;
          }}
        />
        <span>{t("tl.derived.visibleRange")}</span>
      </label>
      <div
        ref={wrapRef}
        class="derived-table-wrap"
        onScroll={(e) => setScrollTop((e.currentTarget as HTMLDivElement).scrollTop)}
      >
        <table class="derived-table">
          <thead>
            <tr>
              <th>t (s)</th>
              {model.columns.map((col) => (
                <th key={col}>{col}</th>
              ))}
            </tr>
          </thead>
          <tbody>
            {above > 0 ? (
              <tr>
                <td
                  colSpan={model.columns.length + 1}
                  style={{ height: `${above}px`, padding: 0, border: 0 }}
                />
              </tr>
            ) : null}
            {rows.slice(start, end).map((row, idx) => {
              const absIdx = start + idx;
              return (
                <tr
                  key={`${row.tNs}-${absIdx}`}
                  class={absIdx === selectedIdx ? "is-cursor-row" : undefined}
                  style={{ height: `${DERIVED_ROW_HEIGHT}px` }}
                  title={rowTitle}
                  onClick={() => jump(row.tSec)}
                >
                  <td class="mono">{row.tSec.toFixed(6)}</td>
                  {model.columns.map((col) => (
                    <td key={col}>{String(row.cells[col] ?? "—")}</td>
                  ))}
                </tr>
              );
            })}
            {below > 0 ? (
              <tr>
                <td
                  colSpan={model.columns.length + 1}
                  style={{ height: `${below}px`, padding: 0, border: 0 }}
                />
              </tr>
            ) : null}
          </tbody>
        </table>
      </div>
    </details>
  );
}

function DerivedDrawerView() {
  const snap = drawerSig.value;
  if (!snap) return null;
  const { state, callbacks, client, pluginPanels, cursorSec, viewStart, viewEnd } = snap;
  const ov = state.derivedOverlay;
  const dialogPanels = pluginPanels.filter((p) => p.slot !== "drawer");

  if (!ov && dialogPanels.length === 0) {
    return <div class="drawer-empty">{t("tl.derived.empty")}</div>;
  }

  const qualityBits = ov ? [ov.label] : [];
  if (ov && ov.lateArrivals > 0) qualityBits.push(`late=${ov.lateArrivals}`);
  if (ov && ov.subscriberSkipped > 0) qualityBits.push(`skipped=${ov.subscriberSkipped}`);

  return (
    <>
      {ov ? (
        <>
          <div class="cursor-toolbar derived-toolbar">
            <span class={`event-tag ${ov.tentative ? "halt" : "reload"}`}>
              {ov.source === "live"
                ? ov.tentative
                  ? t("tl.derived.liveTentative")
                  : t("tl.derived.live")
                : ov.cacheHit
                  ? t("tl.derived.sidecarHit")
                  : t("tl.derived.recompute")}
            </span>
            <span class="mono">{qualityBits.join(" · ")}</span>
            <span class="spacer" />
            <button
              type="button"
              class="mini-btn"
              onClick={() => {
                clearOfflineDerivedFromTimeline(state);
                callbacks.onCleared();
              }}
            >
              {t("tl.derived.clear")}
            </button>
          </div>

          {ov.warnings.map((warn, i) => (
            <div key={`warn-${i}`} class="derived-warn">
              {warn}
            </div>
          ))}

          {ov.spans.length > 0 ? (
            <div class="derived-spans-strip">
              {ov.spans.map((sp, i) => (
                <button
                  key={`${sp.label}-${sp.startSec}-${i}`}
                  type="button"
                  class={`mini-btn derived-span-pill sev-${sp.severity}`}
                  title={sp.detail}
                  onClick={() => callbacks.focusSpan(sp.startSec, sp.endSec)}
                >
                  {sp.label} ({formatSeconds(sp.startSec)}..{formatSeconds(sp.endSec)})
                </button>
              ))}
            </div>
          ) : null}

          {ov.diagnostics.length > 0 ? (
            <div class="derived-cards">
              {ov.diagnostics.map((card) => (
                <article
                  key={`${ov.source}:${card.id}`}
                  class={`derived-card sev-${card.severity}`}
                >
                  <div class="derived-card-head">
                    <strong>{card.title}</strong>
                    {card.tSec !== null ? (
                      <button
                        type="button"
                        class="mini-btn"
                        onClick={() => callbacks.jumpToTime(card.tSec!)}
                      >
                        @ {formatSeconds(card.tSec)}
                      </button>
                    ) : null}
                  </div>
                  <p>{card.summary}</p>
                  {card.note ? <small>{card.note}</small> : null}
                  {card.evidence?.length || Object.keys(card.metrics ?? {}).length ? (
                    <details>
                      <summary>{t("tl.derived.metricsEvidence")}</summary>
                      <pre>
                        {JSON.stringify(
                          { metrics: card.metrics, evidence: card.evidence },
                          null,
                          2,
                        )}
                      </pre>
                    </details>
                  ) : null}
                </article>
              ))}
            </div>
          ) : null}

          {ov.tables.map((tbl) => (
            <DerivedTableSection
              key={tableKey(ov.source, tbl.id)}
              model={tbl}
              cursorSec={cursorSec}
              viewStart={viewStart}
              viewEnd={viewEnd}
              jump={callbacks.jumpToTime}
            />
          ))}
        </>
      ) : null}

      {client && dialogPanels.length > 0 ? (
        <div class="derived-spans-strip">
          {dialogPanels.map((p) => (
            <button
              key={p.id}
              type="button"
              class="mini-btn"
              onClick={() => openSandboxedPluginDialog(client, state, p, callbacks)}
            >
              {t("tl.derived.pluginUi")}: {p.title}
            </button>
          ))}
        </div>
      ) : null}
    </>
  );
}

export function updateDerivedBadge(state: TimelineState): void {
  const badge = document.getElementById("derived-badge-count");
  if (!badge) return;
  const ov = state.derivedOverlay;
  const count = ov
    ? ov.spans.length +
      ov.diagnostics.length +
      ov.tables.reduce((sum, tbl) => sum + tbl.rows.length, 0)
    : 0;
  badge.textContent = String(count);
}

export function syncDerivedCursor(state: TimelineState): void {
  const host = document.getElementById("drawer-derived");
  const cur = drawerSig.peek();
  if (!host || host.hidden || !cur || !state.derivedOverlay) return;
  drawerSig.value = {
    ...cur,
    cursorSec: state.sampleCursor ?? state.cursorA,
    viewStart: state.viewEnd - spanSeconds(state.division),
    viewEnd: state.viewEnd,
  };
}

export function syncDerivedViewport(state: TimelineState): void {
  const host = document.getElementById("drawer-derived");
  const cur = drawerSig.peek();
  if (!host || host.hidden || !cur) return;
  drawerSig.value = {
    ...cur,
    viewStart: state.viewEnd - spanSeconds(state.division),
    viewEnd: state.viewEnd,
  };
}

/** Render the `#drawer-derived` pane synchronized with the main Timeline cursors. */
export function renderDerivedDrawer(
  state: TimelineState,
  callbacks: DerivedDrawerCallbacks,
  client?: Client,
  pluginPanels: readonly PluginUiEntry[] = [],
): void {
  updateDerivedBadge(state);
  const host = document.getElementById("drawer-derived");
  if (!host || host.hidden) return;
  if (!mountedHosts.has(host)) {
    mountedHosts.add(host);
    render(<DerivedDrawerView />, host);
  }
  drawerSig.value = {
    state,
    callbacks,
    client,
    pluginPanels,
    cursorSec: state.sampleCursor ?? state.cursorA,
    viewStart: state.viewEnd - spanSeconds(state.division),
    viewEnd: state.viewEnd,
  };
}
