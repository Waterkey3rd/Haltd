import type { BackendSeriesStats, Client } from "../client";
import { getLocale, t } from "../i18n";
import { formatFrequency, formatNumber, formatSeconds } from "./math";
import { isSeriesVisible, NS, type TimelineState, valueAt } from "./state";

interface InspectorDomCache {
  drawer: HTMLElement | null;
  pane: HTMLElement | null;
  output: HTMLElement | null;
  sEl: HTMLElement | null;
  aEl: HTMLElement | null;
  bEl: HTMLElement | null;
  dtEl: HTMLElement | null;
  freqEl: HTMLElement | null;
  pinsWrap: HTMLElement | null;
  zoomBtn: HTMLButtonElement | null;
  clearBtn: HTMLButtonElement | null;
  thead: HTMLTableSectionElement | null;
  tbody: HTMLTableSectionElement | null;
  pinValEls: Map<number, HTMLElement>;
  pinKey: string;
  headerSpecKey: string;
  rowStructureKey: string;
  rowCells: HTMLTableCellElement[][];
}

let inspectorCache: InspectorDomCache | null = null;
let statsClient: Client | null = null;
let statsTimer: number | undefined;
let statsSeq = 0;

/** Binds the RPC client so cursor A..B range statistics query backend `timeline.stats`. */
export function bindCursorStatsClient(client: Client): void {
  statsClient = client;
}

function getInspectorDom(): InspectorDomCache {
  if (!inspectorCache) {
    const byId = <T extends HTMLElement>(id: string) => document.getElementById(id) as T | null;
    inspectorCache = {
      drawer: byId("bottom-drawer"),
      pane: byId("drawer-cursors"),
      output: byId("measure"),
      sEl: byId("cursor-s-val"),
      aEl: byId("cursor-a-val"),
      bEl: byId("cursor-b-val"),
      dtEl: byId("cursor-dt-val"),
      freqEl: byId("cursor-freq-val"),
      pinsWrap: byId("cursor-pins"),
      zoomBtn: byId<HTMLButtonElement>("cursor-zoom"),
      clearBtn: byId<HTMLButtonElement>("cursor-clear"),
      thead: byId<HTMLTableSectionElement>("cursor-thead"),
      tbody: byId<HTMLTableSectionElement>("cursor-tbody"),
      pinValEls: new Map(),
      pinKey: "",
      headerSpecKey: "",
      rowStructureKey: "",
      rowCells: [],
    };
  }
  return inspectorCache;
}

function setTextIfChanged(el: HTMLElement | null, text: string): void {
  if (el && el.textContent !== text) {
    el.textContent = text;
  }
}

function scheduleBackendRangeStats(state: TimelineState, visibleIds: readonly number[]): void {
  if (!statsClient || state.cursorA === null || state.cursorB === null || visibleIds.length === 0) {
    if (state.cursorRangeStatsKey !== "") {
      state.cursorRangeStatsKey = "";
      state.cursorRangeStats.clear();
    }
    return;
  }
  const loSec = Math.min(state.cursorA, state.cursorB);
  const hiSec = Math.max(state.cursorA, state.cursorB);
  if (hiSec - loSec <= 1e-9) return;
  const t0Ns = Math.round(loSec * NS);
  const t1Ns = Math.round(hiSec * NS);
  if (t1Ns <= t0Ns) return;

  const offlineViewId = state.offlineView?.viewId;
  const key = `${visibleIds.join(",")}|${t0Ns}|${t1Ns}|${state.lastRevision}|${offlineViewId ?? "live"}`;
  if (key === state.cursorRangeStatsKey) return;
  state.cursorRangeStatsKey = key;

  if (statsTimer !== undefined) {
    window.clearTimeout(statsTimer);
  }
  const client = statsClient;
  const reqSeq = ++statsSeq;
  statsTimer = window.setTimeout(() => {
    statsTimer = undefined;
    void client
      .call<{ stats: BackendSeriesStats[] }>("timeline.stats", {
        seriesIds: visibleIds,
        t0: t0Ns,
        t1: t1Ns,
        ...(offlineViewId !== undefined ? { viewId: offlineViewId } : {}),
      })
      .then((reply) => {
        if (reqSeq !== statsSeq) return;
        state.cursorRangeStats.clear();
        for (const item of reply.stats ?? []) {
          state.cursorRangeStats.set(item.seriesId, item);
        }
        updateCursorInspector(state);
      })
      .catch(() => {
        // Reconnecting or playback source changed; next update retries.
      });
  }, 60);
}

export function updateCursorInspector(state: TimelineState): void {
  const dom = getInspectorDom();
  const visibleSeries = state.series.filter((item) => isSeriesVisible(state, item));

  if (dom.output) {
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
    setTextIfChanged(dom.output, text);
  }

  // Skip all drawer table/chip DOM work when the cursor inspector pane is closed.
  if (!dom.drawer || dom.drawer.hidden || !dom.pane || dom.pane.hidden) {
    return;
  }

  const fmtS = (v: number | null) => (v !== null ? `${v.toFixed(4)} s` : "—");
  setTextIfChanged(dom.sEl, fmtS(state.sampleCursor));
  setTextIfChanged(dom.aEl, fmtS(state.cursorA));
  setTextIfChanged(dom.bEl, fmtS(state.cursorB));

  const pinIdsKey = state.pins.map((p) => p.id).join(",");
  if (dom.pinsWrap) {
    if (dom.pinKey !== pinIdsKey) {
      dom.pinKey = pinIdsKey;
      dom.pinValEls.clear();
      dom.pinsWrap.replaceChildren(
        ...state.pins.map((pin) => {
          const chip = document.createElement("div");
          chip.className = "cursor-chip cursor-pin";
          const lbl = document.createElement("span");
          lbl.className = "chip-label";
          lbl.textContent = pin.label;
          const val = document.createElement("span");
          val.className = "chip-val";
          val.textContent = `${pin.t.toFixed(4)} s`;
          dom.pinValEls.set(pin.id, val);
          chip.append(lbl, val);
          return chip;
        }),
      );
    } else {
      for (const pin of state.pins) {
        setTextIfChanged(dom.pinValEls.get(pin.id) ?? null, `${pin.t.toFixed(4)} s`);
      }
    }
  }

  const hideClear = state.cursorA === null && state.cursorB === null && state.sampleCursor === null;
  if (dom.clearBtn && dom.clearBtn.hidden !== hideClear) dom.clearBtn.hidden = hideClear;
  const hasAB = state.cursorA !== null && state.cursorB !== null;
  if (dom.zoomBtn && dom.zoomBtn.hidden !== !hasAB) dom.zoomBtn.hidden = !hasAB;

  const headerSpec = `${getLocale()}|${hasAB ? "AB" : "pt"}|${state.pins.map((p) => `${p.id}:${p.t.toFixed(3)}`).join(",")}`;
  if (dom.thead && dom.headerSpecKey !== headerSpec) {
    dom.headerSpecKey = headerSpec;
    const headerRow = document.createElement("tr");
    const baseCols = [t("tl.cursor.signal"), "S", "A", "B", "ΔV (B−A)", "dV/dt"];
    for (const label of baseCols) {
      const th = document.createElement("th");
      th.textContent = label;
      headerRow.append(th);
    }
    if (hasAB) {
      for (const label of ["Min", "Max", "Avg", "RMS", "P-P"]) {
        const th = document.createElement("th");
        th.textContent = label;
        th.title = t("tl.cursor.rangeStatsTitle");
        headerRow.append(th);
      }
    }
    for (const pin of state.pins) {
      const th = document.createElement("th");
      th.textContent = `${pin.label} (${pin.t.toFixed(3)}s)`;
      th.title = `${pin.label} @ ${pin.t.toFixed(4)} s`;
      headerRow.append(th);
    }
    dom.thead.replaceChildren(headerRow);
  }

  if (!dom.tbody) return;
  if (
    state.cursorA === null &&
    state.cursorB === null &&
    state.sampleCursor === null &&
    state.pins.length === 0
  ) {
    if (dom.rowStructureKey !== "") {
      dom.rowStructureKey = "";
      dom.rowCells = [];
      dom.tbody.replaceChildren();
    }
    setTextIfChanged(dom.dtEl, "—");
    setTextIfChanged(dom.freqEl, "—");
    return;
  }

  const dt = hasAB ? state.cursorB! - state.cursorA! : 0;
  setTextIfChanged(dom.dtEl, hasAB ? formatSeconds(dt) : "—");
  setTextIfChanged(dom.freqEl, hasAB ? formatFrequency(dt) : "—");

  const activeIds = visibleSeries.filter((s) => s.actualMode !== "none").map((s) => s.seriesId);
  scheduleBackendRangeStats(state, activeIds);

  const statsColCount = hasAB ? 5 : 0;
  const colCount = 6 + statsColCount + state.pins.length;
  const nextRowKey = `${visibleSeries.map((s) => s.seriesId).join(",")}|${hasAB ? "AB" : "pt"}|${pinIdsKey}`;
  if (dom.rowStructureKey !== nextRowKey) {
    dom.rowStructureKey = nextRowKey;
    dom.rowCells = [];
    const rows = visibleSeries.map((item) => {
      const tr = document.createElement("tr");
      const cells: HTMLTableCellElement[] = [];
      for (let c = 0; c < colCount; c++) {
        const td = document.createElement("td");
        if (c === 0) {
          td.title = item.name;
          td.textContent = item.name;
        }
        cells.push(td);
        tr.append(td);
      }
      dom.rowCells.push(cells);
      return tr;
    });
    dom.tbody.replaceChildren(...rows);
  }

  for (let r = 0; r < visibleSeries.length; r++) {
    const item = visibleSeries[r];
    const cells = dom.rowCells[r];
    if (!cells) continue;
    const vs = state.sampleCursor !== null ? valueAt(state, item, state.sampleCursor) : null;
    const va = state.cursorA !== null ? valueAt(state, item, state.cursorA) : null;
    const vb = state.cursorB !== null ? valueAt(state, item, state.cursorB) : null;
    const dv = va !== null && vb !== null ? vb - va : null;
    const slope = dv !== null && Math.abs(dt) > 1e-12 ? dv / dt : null;

    setTextIfChanged(cells[0], item.name);
    setTextIfChanged(cells[1], formatNumber(vs, 5));
    setTextIfChanged(cells[2], formatNumber(va, 5));
    setTextIfChanged(cells[3], formatNumber(vb, 5));
    setTextIfChanged(cells[4], formatNumber(dv, 5));
    setTextIfChanged(cells[5], slope !== null ? `${formatNumber(slope, 4)}/s` : "—");

    if (hasAB) {
      const st = state.cursorRangeStats.get(item.seriesId);
      const warnSuffix = st?.nonuniformWarning ? " ⚠" : "";
      const warnTip = st?.nonuniformWarning ? t("tl.cursor.nonuniformWarn") : "";
      setTextIfChanged(cells[6], formatNumber(st?.min, 5));
      setTextIfChanged(cells[7], formatNumber(st?.max, 5));
      setTextIfChanged(cells[8], st ? `${formatNumber(st.mean, 5)}${warnSuffix}` : "—");
      setTextIfChanged(cells[9], st ? `${formatNumber(st.rms, 5)}${warnSuffix}` : "—");
      setTextIfChanged(cells[10], formatNumber(st?.p2p, 5));
      if (cells[8].title !== warnTip) cells[8].title = warnTip;
      if (cells[9].title !== warnTip) cells[9].title = warnTip;
    }

    const pinBase = 6 + statsColCount;
    for (let p = 0; p < state.pins.length; p++) {
      setTextIfChanged(cells[pinBase + p], formatNumber(valueAt(state, item, state.pins[p].t), 5));
    }
  }
}
