/**
 * Declarative Preact bottom-drawer pane for derived Spans, virtualized Tables,
 * Diagnostics cards, and modal plugin UI launchers.
 */

import { useEffect, useMemo, useRef, useState } from "preact/hooks";
import { t } from "../i18n";
import { DERIVED_ROW_HEIGHT, tableWindow } from "./derivedTable";
import {
  clearOfflineDerivedFromTimeline,
  type DerivedTableView,
  nearestTableRowIndex,
} from "./derivedView";
import { formatSeconds, spanSeconds } from "./math";
import type { TimelineState } from "./state";
import type { TimelineStore } from "./store";

export const tableKey = (source: string, id: string): string => JSON.stringify([source, id]);

export function derivedOverlayCount(state: TimelineState): number {
  const ov = state.derivedOverlay;
  if (!ov) return 0;
  return (
    ov.spans.length +
    ov.diagnostics.length +
    ov.tables.reduce((sum, tbl) => sum + tbl.rows.length, 0)
  );
}

function DerivedTableSection({
  model,
  cursorSec,
  viewStart,
  viewEnd,
  jump,
}: {
  model: DerivedTableView;
  cursorSec: number | null;
  viewStart: number;
  viewEnd: number;
  jump: (tSec: number) => void;
}) {
  const [visibleOnly, setVisibleOnly] = useState(false);
  const [scrollTop, setScrollTop] = useState(0);
  const wrapRef = useRef<HTMLDivElement>(null);
  const prevCursorRef = useRef<number | null>(null);

  const rows = useMemo(
    () =>
      visibleOnly ? model.rows.filter((r) => r.tSec >= viewStart && r.tSec <= viewEnd) : model.rows,
    [model.rows, visibleOnly, viewStart, viewEnd],
  );
  const selectedIdx = useMemo(() => nearestTableRowIndex(rows, cursorSec), [rows, cursorSec]);

  useEffect(() => {
    if (cursorSec === prevCursorRef.current) return;
    prevCursorRef.current = cursorSec;
    if (selectedIdx >= 0 && wrapRef.current) {
      const nextTop = Math.max(0, (selectedIdx - 3) * DERIVED_ROW_HEIGHT);
      wrapRef.current.scrollTop = nextTop;
      setScrollTop(nextTop);
    }
  }, [cursorSec, selectedIdx]);

  const { start, end, above, below } = tableWindow(
    rows.length,
    Math.min(scrollTop, Math.max(0, rows.length - 1) * DERIVED_ROW_HEIGHT),
  );
  const spacer = (h: number) =>
    h > 0 && (
      <tr>
        <td
          colSpan={model.columns.length + 1}
          style={{ height: `${h}px`, padding: 0, border: 0 }}
        />
      </tr>
    );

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
            {spacer(above)}
            {rows.slice(start, end).map((row, idx) => (
              <tr
                key={`${row.tNs}-${start + idx}`}
                class={start + idx === selectedIdx ? "is-cursor-row" : undefined}
                style={{ height: `${DERIVED_ROW_HEIGHT}px` }}
                title={t("tl.derived.jumpRowTitle")}
                onClick={() => jump(row.tSec)}
              >
                <td class="mono">{row.tSec.toFixed(6)}</td>
                {model.columns.map((col) => (
                  <td key={col}>{String(row.cells[col] ?? "—")}</td>
                ))}
              </tr>
            ))}
            {spacer(below)}
          </tbody>
        </table>
      </div>
    </details>
  );
}

export function DerivedDrawerPane({ store }: { store: TimelineStore }) {
  void store.derivedTick.value;
  void store.uiRev.value;
  void store.localeTick.value;

  const { state } = store;
  const ov = state.derivedOverlay;
  const dialogPanels = store.pluginPanels.value.filter((p) => p.slot === "dialog");
  if (!ov && dialogPanels.length === 0) {
    return <div class="drawer-empty">{t("tl.derived.empty")}</div>;
  }

  const cursorSec = state.sampleCursor ?? state.cursorA;
  const viewEnd = state.viewEnd;
  const viewStart = viewEnd - spanSeconds(state.division);
  const qualityBits = ov
    ? [
        ov.label,
        ov.lateArrivals > 0 && `late=${ov.lateArrivals}`,
        ov.subscriberSkipped > 0 && `skipped=${ov.subscriberSkipped}`,
      ].filter(Boolean)
    : [];

  return (
    <>
      {ov && (
        <>
          <div class="cursor-toolbar derived-toolbar">
            <span class={`event-tag ${ov.tentative ? "halt" : "reload"}`}>
              {t(
                ov.source === "live"
                  ? ov.tentative
                    ? "tl.derived.liveTentative"
                    : "tl.derived.live"
                  : ov.cacheHit
                    ? "tl.derived.sidecarHit"
                    : "tl.derived.recompute",
              )}
            </span>
            <span class="mono">{qualityBits.join(" · ")}</span>
            <span class="spacer" />
            <button
              type="button"
              class="mini-btn"
              onClick={() => {
                clearOfflineDerivedFromTimeline(state);
                store.rebuild();
                store.derivedTick.value = store.derivedTick.peek() + 1;
                store.queryCtrl.requestRefresh();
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

          {ov.spans.length > 0 && (
            <div class="derived-spans-strip">
              {ov.spans.map((sp, i) => (
                <button
                  key={`${sp.label}-${sp.startSec}-${i}`}
                  type="button"
                  class={`mini-btn derived-span-pill sev-${sp.severity}`}
                  title={sp.detail}
                  onClick={() =>
                    store.seriesActions.interactionCallbacks.onFocusSpan(sp.startSec, sp.endSec)
                  }
                >
                  {sp.label} ({formatSeconds(sp.startSec)}..{formatSeconds(sp.endSec)})
                </button>
              ))}
            </div>
          )}

          {ov.diagnostics.length > 0 && (
            <div class="derived-cards">
              {ov.diagnostics.map((card) => (
                <article
                  key={`${ov.source}:${card.id}`}
                  class={`derived-card sev-${card.severity}`}
                >
                  <div class="derived-card-head">
                    <strong>{card.title}</strong>
                    {card.tSec !== null && (
                      <button
                        type="button"
                        class="mini-btn"
                        onClick={() => card.tSec !== null && store.jumpToTime(card.tSec)}
                      >
                        @ {formatSeconds(card.tSec)}
                      </button>
                    )}
                  </div>
                  <p>{card.summary}</p>
                  {card.note && <small>{card.note}</small>}
                  {(card.evidence?.length || Object.keys(card.metrics ?? {}).length > 0) && (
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
                  )}
                </article>
              ))}
            </div>
          )}

          {ov.tables.map((tbl) => (
            <DerivedTableSection
              key={tableKey(ov.source, tbl.id)}
              model={tbl}
              cursorSec={cursorSec}
              viewStart={viewStart}
              viewEnd={viewEnd}
              jump={(sec) => store.jumpToTime(sec)}
            />
          ))}
        </>
      )}

      {dialogPanels.length > 0 && (
        <div class="derived-spans-strip">
          {dialogPanels.map((p) => (
            <button
              key={p.id}
              type="button"
              class="mini-btn"
              onClick={() => {
                store.pluginDialog.value = p;
              }}
            >
              {t("tl.derived.pluginUi")}: {p.title}
            </button>
          ))}
        </div>
      )}
    </>
  );
}
