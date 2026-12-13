import type {
  TargetRunState,
  WatchColumnKey,
  WatchFormat,
  WatchpointAccess,
  WatchRowKind,
  WatchRowNode,
} from "../../shared/liveWatchProtocol";
import {
  FORMAT_SHORT_BY_KEY,
  formatScalarValue,
  isEditableExprRow,
  isLocalRow,
  isLocalsGroup,
  isWritableValueRow,
} from "./formatters";
import {
  ADDR_HOVER_TPL,
  CHEVRON_DOWN_SVG,
  CHEVRON_RIGHT_SVG,
  RATE_SELECT_TPL,
  TOGGLE_BTN_DOWN_TPL,
  TOGGLE_BTN_RIGHT_TPL,
  TOGGLE_SPACER_TPL,
  WAVE_HOVER_TPL,
  WP_DOT_TPL,
} from "./icons";

export interface RowDom {
  el: HTMLElement;
  nameCell: HTMLElement;
  toggleSlot: HTMLElement;
  wpDot: HTMLElement | null;
  nameSpan: HTMLElement;
  waveActs: HTMLElement | null;
  valCell: HTMLElement;
  valText: HTMLElement;
  fmtBtn: HTMLButtonElement;
  typeSpan: HTMLElement | null;
  addrCell: HTMLElement | null;
  addrSpan: HTMLElement | null;
  addrHover: HTMLElement | null;
  rateSelect: HTMLSelectElement | null;
  rateDash: HTMLElement | null;
  toggleAlt: boolean;
  lastDepth: number;
  lastParentIsNull: boolean;
  lastRowKind: WatchRowKind | undefined;
  lastStale: boolean;
  lastExpandable: boolean;
  lastExpanded: boolean;
  lastWatchpoint: WatchpointAccess | null;
  lastName: string;
  lastPlottable: boolean;
  lastWritable: boolean;
  lastError: string | null;
  lastText: string;
  lastHasRaw: boolean;
  lastFmt: WatchFormat;
  lastTypeText: string;
  lastAddr: string | null;
  lastAddrText: string;
  lastRate: number;
}

export interface RowRenderEnv {
  columns: WatchColumnKey[];
  connected: boolean;
  runState: TargetRunState;
  freshnessMs: number;
  editing: { id: number; field: "value" | "expr" } | null;
}

export function updateRowFreshness(
  row: WatchRowNode,
  dom: RowDom,
  nearViewport: boolean,
  env: Pick<RowRenderEnv, "connected" | "runState" | "freshnessMs">,
): void {
  const textEl = dom.valText;
  if (!env.connected || row.error) {
    textEl.classList.remove("is-fresh-a", "is-fresh-b", "is-stop-changed");
    if (textEl.style.animationDelay) textEl.style.animationDelay = "";
    return;
  }
  if (env.runState === "halted" && row.changedOnStop) {
    textEl.classList.remove("is-fresh-a", "is-fresh-b");
    if (textEl.style.animationDelay) textEl.style.animationDelay = "";
    textEl.classList.add("is-stop-changed");
    return;
  }
  textEl.classList.remove("is-stop-changed");

  if (!nearViewport || env.freshnessMs <= 0 || row.lastChangedAtMs === null) {
    textEl.classList.remove("is-fresh-a", "is-fresh-b");
    if (textEl.style.animationDelay) textEl.style.animationDelay = "";
    return;
  }
  const elapsed =
    row.elapsedMs !== null ? row.elapsedMs : Math.max(0, Date.now() - row.lastChangedAtMs);
  if (elapsed >= env.freshnessMs) {
    textEl.classList.remove("is-fresh-a", "is-fresh-b");
    if (textEl.style.animationDelay) textEl.style.animationDelay = "";
    return;
  }
  dom.toggleAlt = !dom.toggleAlt;
  textEl.classList.remove("is-fresh-a", "is-fresh-b");
  textEl.classList.add(dom.toggleAlt ? "is-fresh-a" : "is-fresh-b");
  textEl.style.animationDelay = `-${Math.round(elapsed)}ms`;
}

export function createRowDom(row: WatchRowNode, nearViewport: boolean, env: RowRenderEnv): RowDom {
  const el = document.createElement("div");
  el.className = "lw-row";
  if (isLocalsGroup(row)) el.classList.add("lw-row-locals-group");
  if (isLocalRow(row)) el.classList.add("lw-row-local");
  if (row.stale) el.classList.add("is-stale");
  el.dataset.id = String(row.id);
  const parentIsNull = isEditableExprRow(row);
  if (parentIsNull) {
    el.draggable = true;
  }

  // 1. Expression cell
  const nameCell = document.createElement("div");
  nameCell.className = "lw-cell lw-cell-name";
  nameCell.style.paddingLeft = `${7 + row.depth * 14}px`;

  const toggleSlot = (
    row.expandable ? (row.expanded ? TOGGLE_BTN_DOWN_TPL : TOGGLE_BTN_RIGHT_TPL) : TOGGLE_SPACER_TPL
  ).cloneNode(true) as HTMLElement;
  nameCell.append(toggleSlot);

  let wpDot: HTMLElement | null = null;
  if (row.watchpoint) {
    wpDot = WP_DOT_TPL.cloneNode(true) as HTMLElement;
    wpDot.title = `Hardware data breakpoint (${row.watchpoint})`;
    nameCell.append(wpDot);
  }

  const nameSpan = document.createElement("span");
  nameSpan.className = "lw-text-trunc lw-mono";
  nameSpan.textContent = row.name;
  nameCell.append(nameSpan);

  let waveActs: HTMLElement | null = null;
  if (row.plottable) {
    waveActs = WAVE_HOVER_TPL.cloneNode(true) as HTMLElement;
    nameCell.append(waveActs);
  }

  // 2. Value cell
  const valCell = document.createElement("div");
  valCell.className = "lw-cell lw-cell-value";
  const writable = isWritableValueRow(row);
  if (writable) valCell.classList.add("is-writable");
  if (row.error) valCell.classList.add("is-error");

  const valText = document.createElement("span");
  valText.className = "lw-mono lw-val-text";
  const formattedText = isLocalsGroup(row) ? "" : formatScalarValue(row);
  valText.textContent = formattedText;

  const fmtBtn = document.createElement("button");
  fmtBtn.type = "button";
  fmtBtn.className = "lw-fmt-tag";
  fmtBtn.dataset.action = "format";
  fmtBtn.textContent = FORMAT_SHORT_BY_KEY.get(row.format) ?? "auto";
  fmtBtn.hidden = !row.rawHex || isLocalsGroup(row);
  fmtBtn.title = "Click to cycle display format (or right-click row)";

  valCell.append(valText, fmtBtn);
  el.append(nameCell, valCell);

  let typeSpan: HTMLElement | null = null;
  let addrCell: HTMLElement | null = null;
  let addrSpan: HTMLElement | null = null;
  let addrHover: HTMLElement | null = null;
  let rateSelect: HTMLSelectElement | null = null;
  let rateDash: HTMLElement | null = null;

  const typeText = isLocalsGroup(row)
    ? ""
    : row.type
      ? `${row.type}${row.bitRange ? ` ${row.bitRange}` : ""}`
      : "—";
  const addrText = isLocalsGroup(row)
    ? ""
    : row.address
      ? `${row.address}${row.bitRange ?? ""}`
      : "—";

  for (const col of env.columns) {
    if (col === "type") {
      const cell = document.createElement("div");
      cell.className = "lw-cell lw-cell-type";
      typeSpan = document.createElement("span");
      typeSpan.className = "lw-text-trunc lw-mono";
      typeSpan.textContent = typeText;
      typeSpan.title = typeText;
      cell.append(typeSpan);
      el.append(cell);
    } else if (col === "address") {
      addrCell = document.createElement("div");
      addrCell.className = "lw-cell lw-cell-addr";
      addrSpan = document.createElement("span");
      addrSpan.className = "lw-text-trunc lw-mono";
      addrSpan.textContent = addrText;
      addrSpan.title = addrText;
      addrCell.append(addrSpan);
      if (row.address) {
        addrHover = ADDR_HOVER_TPL.cloneNode(true) as HTMLElement;
        addrCell.append(addrHover);
      }
      el.append(addrCell);
    } else if (col === "rate") {
      const cell = document.createElement("div");
      cell.className = "lw-cell lw-cell-rate";
      rateSelect = RATE_SELECT_TPL.cloneNode(true) as HTMLSelectElement;
      rateSelect.value = String(row.rateHz);
      rateDash = document.createElement("span");
      rateDash.className = "lw-rate-dash";
      const isWatch = !isLocalsGroup(row) && !isLocalRow(row);
      rateSelect.hidden = !isWatch;
      rateDash.hidden = isWatch;
      rateDash.textContent = isLocalsGroup(row) ? "" : row.stale ? "stale" : "—";
      cell.append(rateSelect, rateDash);
      el.append(cell);
    }
  }

  const dom: RowDom = {
    el,
    nameCell,
    toggleSlot,
    wpDot,
    nameSpan,
    waveActs,
    valCell,
    valText,
    fmtBtn,
    typeSpan,
    addrCell,
    addrSpan,
    addrHover,
    rateSelect,
    rateDash,
    toggleAlt: false,
    lastDepth: row.depth,
    lastParentIsNull: parentIsNull,
    lastRowKind: row.rowKind,
    lastStale: Boolean(row.stale),
    lastExpandable: row.expandable,
    lastExpanded: row.expanded,
    lastWatchpoint: row.watchpoint,
    lastName: row.name,
    lastPlottable: row.plottable,
    lastWritable: writable,
    lastError: row.error,
    lastText: formattedText,
    lastHasRaw: Boolean(row.rawHex) && !isLocalsGroup(row),
    lastFmt: row.format,
    lastTypeText: typeText,
    lastAddr: row.address,
    lastAddrText: addrText,
    lastRate: row.rateHz,
  };
  updateRowFreshness(row, dom, nearViewport, env);
  return dom;
}

export function updateRowDom(
  row: WatchRowNode,
  dom: RowDom,
  triggerFresh: boolean,
  nearViewport: boolean,
  syncStructure: boolean,
  env: RowRenderEnv,
): void {
  const editingThis = env.editing?.id === row.id ? env.editing.field : null;

  if (syncStructure) {
    if (row.rowKind !== dom.lastRowKind) {
      dom.lastRowKind = row.rowKind;
      dom.el.classList.toggle("lw-row-locals-group", isLocalsGroup(row));
      dom.el.classList.toggle("lw-row-local", isLocalRow(row));
    }
    const nextStale = Boolean(row.stale);
    if (nextStale !== dom.lastStale) {
      dom.lastStale = nextStale;
      dom.el.classList.toggle("is-stale", nextStale);
    }

    const parentIsNull = isEditableExprRow(row);
    if (parentIsNull !== dom.lastParentIsNull) {
      dom.lastParentIsNull = parentIsNull;
      dom.el.draggable = parentIsNull;
    }

    if (editingThis !== "expr") {
      if (row.depth !== dom.lastDepth) {
        dom.lastDepth = row.depth;
        dom.nameCell.style.paddingLeft = `${7 + row.depth * 14}px`;
      }
      if (row.expandable !== dom.lastExpandable || row.expanded !== dom.lastExpanded) {
        if (row.expandable && !dom.lastExpandable) {
          const nextSlot = (row.expanded ? TOGGLE_BTN_DOWN_TPL : TOGGLE_BTN_RIGHT_TPL).cloneNode(
            true,
          ) as HTMLElement;
          dom.toggleSlot.replaceWith(nextSlot);
          dom.toggleSlot = nextSlot;
        } else if (!row.expandable && dom.lastExpandable) {
          const nextSlot = TOGGLE_SPACER_TPL.cloneNode(true) as HTMLElement;
          dom.toggleSlot.replaceWith(nextSlot);
          dom.toggleSlot = nextSlot;
        } else if (row.expandable && row.expanded !== dom.lastExpanded) {
          dom.toggleSlot.replaceChildren(
            (row.expanded ? CHEVRON_DOWN_SVG : CHEVRON_RIGHT_SVG).cloneNode(true),
          );
        }
        dom.lastExpandable = row.expandable;
        dom.lastExpanded = row.expanded;
      }
      if (row.name !== dom.lastName) {
        dom.lastName = row.name;
        dom.nameSpan.textContent = row.name;
      }
      if (row.plottable !== dom.lastPlottable) {
        dom.lastPlottable = row.plottable;
        if (row.plottable && !dom.waveActs) {
          dom.waveActs = WAVE_HOVER_TPL.cloneNode(true) as HTMLElement;
          dom.nameCell.append(dom.waveActs);
        } else if (!row.plottable && dom.waveActs) {
          dom.waveActs.remove();
          dom.waveActs = null;
        }
      }
    }
  }

  if (editingThis !== "expr" && row.watchpoint !== dom.lastWatchpoint) {
    dom.lastWatchpoint = row.watchpoint;
    if (row.watchpoint) {
      if (!dom.wpDot) {
        dom.wpDot = WP_DOT_TPL.cloneNode(true) as HTMLElement;
        dom.nameCell.insertBefore(dom.wpDot, dom.nameSpan);
      }
      dom.wpDot.title = `Hardware data breakpoint (${row.watchpoint})`;
    } else if (dom.wpDot) {
      dom.wpDot.remove();
      dom.wpDot = null;
    }
  }

  let valueMutated = false;
  if (editingThis !== "value") {
    const writable = isWritableValueRow(row);
    if (writable !== dom.lastWritable) {
      dom.lastWritable = writable;
      dom.valCell.classList.toggle("is-writable", writable);
    }
    if (Boolean(row.error) !== Boolean(dom.lastError)) {
      dom.valCell.classList.toggle("is-error", Boolean(row.error));
    }
    if (row.error !== dom.lastError) {
      dom.lastError = row.error;
      valueMutated = true;
    }

    const nextText = isLocalsGroup(row) ? "" : formatScalarValue(row);
    if (nextText !== dom.lastText) {
      dom.lastText = nextText;
      dom.valText.textContent = nextText;
      valueMutated = true;
    }

    const hasRaw = Boolean(row.rawHex) && !isLocalsGroup(row);
    if (hasRaw !== dom.lastHasRaw) {
      dom.lastHasRaw = hasRaw;
      dom.fmtBtn.hidden = !hasRaw;
    }
    if (row.format !== dom.lastFmt) {
      dom.lastFmt = row.format;
      dom.fmtBtn.textContent = FORMAT_SHORT_BY_KEY.get(row.format) ?? "auto";
    }

    if (triggerFresh || (syncStructure && valueMutated)) {
      updateRowFreshness(row, dom, nearViewport, env);
    }
  }

  if (dom.typeSpan) {
    const typeText = isLocalsGroup(row)
      ? ""
      : row.type
        ? `${row.type}${row.bitRange ? ` ${row.bitRange}` : ""}`
        : "—";
    if (typeText !== dom.lastTypeText) {
      dom.lastTypeText = typeText;
      dom.typeSpan.textContent = typeText;
      dom.typeSpan.title = typeText;
    }
  }

  if (dom.addrCell && dom.addrSpan) {
    const addrText = isLocalsGroup(row)
      ? ""
      : row.address
        ? `${row.address}${row.bitRange ?? ""}`
        : "—";
    if (addrText !== dom.lastAddrText) {
      dom.lastAddrText = addrText;
      dom.addrSpan.textContent = addrText;
      dom.addrSpan.title = addrText;
    }
    if (Boolean(row.address) !== Boolean(dom.lastAddr)) {
      if (row.address && !dom.addrHover) {
        dom.addrHover = ADDR_HOVER_TPL.cloneNode(true) as HTMLElement;
        dom.addrCell.append(dom.addrHover);
      } else if (!row.address && dom.addrHover) {
        dom.addrHover.remove();
        dom.addrHover = null;
      }
    }
    dom.lastAddr = row.address;
  }

  if (dom.rateSelect && dom.rateDash) {
    const isWatch = !isLocalsGroup(row) && !isLocalRow(row);
    dom.rateSelect.hidden = !isWatch;
    dom.rateDash.hidden = isWatch;
    dom.rateDash.textContent = isLocalsGroup(row) ? "" : row.stale ? "stale" : "—";
    if (isWatch && row.rateHz !== dom.lastRate) {
      dom.lastRate = row.rateHz;
      dom.rateSelect.value = String(row.rateHz);
    }
  }
}
