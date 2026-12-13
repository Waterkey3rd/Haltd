import type {
  WatchColumnKey,
  WatchRowNode,
  WebviewToHostMessage,
} from "../../shared/liveWatchProtocol";
import {
  FORMAT_OPTIONS,
  formatScalarValue,
  formatTooltip,
  isEditableExprRow,
  isLocalRow,
  isLocalsGroup,
  isRemovableRow,
  isWritableValueRow,
} from "./formatters";
import type { RowDom } from "./rowRenderer";

export interface TableInteractionHost {
  readonly tableWrap: HTMLElement;
  readonly headerEl: HTMLElement;
  readonly bodyEl: HTMLElement;
  readonly addInput: HTMLInputElement;
  postMessage(message: WebviewToHostMessage): void;
  getActiveColumns(): Array<"name" | "value" | WatchColumnKey>;
  setColumnWidth(col: "name" | "value" | WatchColumnKey, width: number): void;
  getWidthsPayload(): Record<"name" | "value" | WatchColumnKey, number>;
  showHeaderContextMenu(x: number, y: number): void;
  showRowContextMenu(row: WatchRowNode, x: number, y: number): void;
  getRows(): WatchRowNode[];
  getById(id: number): WatchRowNode | undefined;
  getRowDom(id: number): RowDom | undefined;
  getSelectedIds(): Set<number>;
  setSelection(ids: Set<number>, focusedId: number | null): void;
  getFocusedId(): number | null;
  getVisibleRows(): WatchRowNode[];
  openFilter(): void;
  getEditing(): { id: number; field: "value" | "expr" } | null;
  setEditing(next: { id: number; field: "value" | "expr" } | null): void;
  scheduleGridResize(): void;
  refreshRowAfterEdit(id: number): void;
}

function rowFromTarget(
  target: EventTarget | null,
  host: Pick<TableInteractionHost, "getById">,
): { rowEl: HTMLElement; row: WatchRowNode } | null {
  if (!(target instanceof Element)) return null;
  const rowEl = target.closest<HTMLElement>(".lw-row");
  const rawId = rowEl?.dataset.id;
  if (!rowEl || !rawId) return null;
  const row = host.getById(Number(rawId));
  return row ? { rowEl, row } : null;
}

export function renderHeaderColumns(host: TableInteractionHost): void {
  const cols = host.getActiveColumns();
  const labels: Record<"name" | "value" | WatchColumnKey, string> = {
    name: "Expression",
    value: "Value",
    type: "Type",
    address: "Address",
    rate: "Rate",
  };

  const children: HTMLElement[] = [];
  for (const col of cols) {
    const th = document.createElement("div");
    th.className = "lw-th";
    th.textContent = labels[col];
    th.title = "Right-click to toggle columns";
    th.addEventListener("contextmenu", (e) => {
      e.preventDefault();
      host.showHeaderContextMenu(e.clientX, e.clientY);
    });

    const resizer = document.createElement("div");
    resizer.className = "lw-col-resizer";
    resizer.addEventListener("mousedown", (e) => {
      e.preventDefault();
      e.stopPropagation();
      const startX = e.clientX;
      const startW = th.getBoundingClientRect().width;
      resizer.classList.add("is-dragging");
      const onMove = (me: MouseEvent) => {
        const nextW = Math.max(54, Math.min(520, Math.round(startW + (me.clientX - startX))));
        host.setColumnWidth(col, nextW);
        host.scheduleGridResize();
      };
      const onUp = () => {
        resizer.classList.remove("is-dragging");
        window.removeEventListener("mousemove", onMove);
        window.removeEventListener("mouseup", onUp);
        host.postMessage({ type: "setColumnWidths", widths: host.getWidthsPayload() });
      };
      window.addEventListener("mousemove", onMove);
      window.addEventListener("mouseup", onUp);
    });

    th.append(resizer);
    children.push(th);
  }
  host.headerEl.replaceChildren(...children);
}

export function startInlineEdit(
  id: number,
  field: "value" | "expr",
  host: TableInteractionHost,
): void {
  const row = host.getById(id);
  const dom = host.getRowDom(id);
  if (!row || !dom) return;
  if (field === "value" && !row.writable) return;
  if (field === "expr" && row.parent !== null) return;

  host.setEditing({ id, field });
  const hostCell = field === "value" ? dom.valCell : dom.nameCell;

  const prevChildren = [...hostCell.childNodes];
  const input = document.createElement("input");
  input.className = "lw-inline-input";
  input.type = "text";
  input.value = field === "value" ? formatScalarValue(row) : row.expr;
  hostCell.replaceChildren(input);
  input.focus();
  input.select();

  let finished = false;
  const cleanup = (commit: boolean) => {
    if (finished) return;
    finished = true;
    const nextText = input.value.trim();
    host.setEditing(null);
    hostCell.replaceChildren(...prevChildren);
    host.tableWrap.focus();
    if (commit && nextText) {
      if (field === "value") {
        host.postMessage({ type: "write", id, value: nextText });
      } else {
        host.postMessage({ type: "modify", id, expr: nextText });
      }
    } else {
      host.refreshRowAfterEdit(id);
    }
  };

  input.addEventListener("keydown", (e) => {
    e.stopPropagation();
    if (e.key === "Enter") {
      e.preventDefault();
      cleanup(true);
    } else if (e.key === "Escape") {
      e.preventDefault();
      cleanup(false);
    }
  });
  input.addEventListener("blur", () => cleanup(false));
}

export function wireBodyDelegation(host: TableInteractionHost): void {
  let dragRootId: number | null = null;
  let dragOverRowEl: HTMLElement | null = null;

  host.bodyEl.addEventListener("click", (e) => {
    const target = e.target as Element | null;
    if (target?.closest(".lw-rate-select, .lw-inline-input")) {
      return;
    }
    const hit = rowFromTarget(target, host);
    if (!hit) return;
    const { row } = hit;

    const actEl = target?.closest<HTMLElement>("[data-action]");
    if (actEl) {
      e.stopPropagation();
      switch (actEl.dataset.action) {
        case "toggle":
          host.postMessage({ type: row.expanded ? "collapse" : "expand", id: row.id });
          break;
        case "plot":
          host.postMessage({ type: "addToTimeline", exprs: [row.expr] });
          break;
        case "format": {
          const idx = FORMAT_OPTIONS.findIndex((f) => f.key === row.format);
          const next = FORMAT_OPTIONS[(idx + 1) % FORMAT_OPTIONS.length].key;
          host.postMessage({ type: "setFormat", id: row.id, format: next });
          break;
        }
        case "memory":
          if (row.address) {
            host.postMessage({ type: "viewMemory", address: row.address, name: row.expr });
          }
          break;
        case "copy-addr":
          if (row.address) {
            host.postMessage({ type: "copy", text: row.address });
          }
          break;
      }
      return;
    }

    host.tableWrap.focus();
    const nextSel = new Set(host.getSelectedIds());
    if (e.ctrlKey || e.metaKey) {
      if (nextSel.has(row.id)) nextSel.delete(row.id);
      else nextSel.add(row.id);
      host.setSelection(nextSel, row.id);
    } else {
      host.setSelection(new Set([row.id]), row.id);
    }
  });

  host.bodyEl.addEventListener("dblclick", (e) => {
    const target = e.target as Element | null;
    if (target?.closest(".lw-fmt-tag, [data-action], .lw-rate-select, .lw-inline-input")) {
      return;
    }
    const hit = rowFromTarget(target, host);
    if (!hit) return;
    const { row } = hit;

    if (target?.closest(".lw-cell-value")) {
      if (isWritableValueRow(row)) {
        e.stopPropagation();
        startInlineEdit(row.id, "value", host);
      }
      return;
    }
    if (target?.closest(".lw-cell-name") && isEditableExprRow(row)) {
      e.stopPropagation();
      startInlineEdit(row.id, "expr", host);
    }
  });

  host.bodyEl.addEventListener("contextmenu", (e) => {
    const hit = rowFromTarget(e.target, host);
    if (!hit) return;
    e.preventDefault();
    const { row } = hit;
    if (!host.getSelectedIds().has(row.id)) {
      host.setSelection(new Set([row.id]), row.id);
    }
    host.showRowContextMenu(row, e.clientX, e.clientY);
  });

  host.bodyEl.addEventListener("change", (e) => {
    const target = e.target;
    if (!(target instanceof HTMLSelectElement) || !target.classList.contains("lw-rate-select")) {
      return;
    }
    const hit = rowFromTarget(target, host);
    if (!hit) return;
    const hz = Number(target.value);
    host.postMessage({ type: "setRate", ids: [hit.row.id], rateHz: hz });
  });

  host.bodyEl.addEventListener("mouseover", (e) => {
    const target = e.target as Element | null;
    const cell = target?.closest<HTMLElement>(".lw-cell-name, .lw-cell-value");
    if (!cell) return;
    const hit = rowFromTarget(cell, host);
    if (!hit) return;
    const tip = formatTooltip(hit.row);
    if (cell.title !== tip) {
      cell.title = tip;
    }
  });

  host.bodyEl.addEventListener("dragstart", (e) => {
    const hit = rowFromTarget(e.target, host);
    if (!hit || !isEditableExprRow(hit.row)) {
      e.preventDefault();
      return;
    }
    dragRootId = hit.row.id;
    e.dataTransfer?.setData("text/plain", String(hit.row.id));
  });

  host.bodyEl.addEventListener("dragover", (e) => {
    const hit = rowFromTarget(e.target, host);
    if (!hit || !isEditableExprRow(hit.row) || dragRootId === null || dragRootId === hit.row.id) {
      return;
    }
    e.preventDefault();
    if (dragOverRowEl && dragOverRowEl !== hit.rowEl) {
      dragOverRowEl.classList.remove("is-drop-above");
    }
    dragOverRowEl = hit.rowEl;
    hit.rowEl.classList.add("is-drop-above");
  });

  host.bodyEl.addEventListener("dragleave", (e) => {
    if (!dragOverRowEl) return;
    const hit = rowFromTarget(e.target, host);
    if (hit && hit.rowEl === dragOverRowEl && !hit.rowEl.contains(e.relatedTarget as Node | null)) {
      hit.rowEl.classList.remove("is-drop-above");
      dragOverRowEl = null;
    }
  });

  host.bodyEl.addEventListener("drop", (e) => {
    if (dragOverRowEl) {
      dragOverRowEl.classList.remove("is-drop-above");
      dragOverRowEl = null;
    }
    const hit = rowFromTarget(e.target, host);
    if (!hit || !isEditableExprRow(hit.row) || dragRootId === null || dragRootId === hit.row.id) {
      dragRootId = null;
      return;
    }
    e.preventDefault();
    const targetId = hit.row.id;
    const fromId = dragRootId;
    dragRootId = null;
    const roots = host
      .getRows()
      .filter((r) => isEditableExprRow(r))
      .map((r) => r.id);
    const fromIdx = roots.indexOf(fromId);
    const toIdx = roots.indexOf(targetId);
    if (fromIdx < 0 || toIdx < 0) return;
    const [moved] = roots.splice(fromIdx, 1);
    roots.splice(toIdx, 0, moved);
    host.postMessage({ type: "reorder", rootIds: roots });
  });

  host.bodyEl.addEventListener("dragend", () => {
    dragRootId = null;
    if (dragOverRowEl) {
      dragOverRowEl.classList.remove("is-drop-above");
      dragOverRowEl = null;
    }
  });
}

export function handleTableKeyDown(e: KeyboardEvent, host: TableInteractionHost): void {
  const target = e.target as HTMLElement | null;
  if (
    target &&
    (target.tagName === "INPUT" || target.tagName === "SELECT" || target.tagName === "TEXTAREA")
  ) {
    return;
  }
  if (host.getEditing()) {
    return;
  }

  const mod = e.ctrlKey || e.metaKey;
  const visibleRows = host.getVisibleRows();
  const focusedId = host.getFocusedId();
  const curIdx = focusedId !== null ? visibleRows.findIndex((r) => r.id === focusedId) : -1;
  const focused = curIdx >= 0 ? visibleRows[curIdx] : undefined;
  const selectedIds = host.getSelectedIds();

  if (mod && e.key.toLowerCase() === "f") {
    e.preventDefault();
    host.openFilter();
    return;
  }

  if (!mod && (e.key === "/" || e.key === "+")) {
    e.preventDefault();
    host.addInput.focus();
    return;
  }

  if (e.key === "ArrowDown" || e.key === "ArrowUp") {
    if (visibleRows.length === 0) return;
    e.preventDefault();
    const delta = e.key === "ArrowDown" ? 1 : -1;
    const nextIdx = curIdx < 0 ? 0 : Math.max(0, Math.min(visibleRows.length - 1, curIdx + delta));
    const nextRow = visibleRows[nextIdx];
    const nextSel = e.shiftKey ? new Set(selectedIds) : new Set<number>();
    nextSel.add(nextRow.id);
    host.setSelection(nextSel, nextRow.id);
    host.getRowDom(nextRow.id)?.el.scrollIntoView({ block: "nearest" });
    return;
  }

  if (e.key === "ArrowRight" && focused) {
    e.preventDefault();
    if (focused.expandable && !focused.expanded) {
      host.postMessage({ type: "expand", id: focused.id });
    }
    return;
  }

  if (e.key === "ArrowLeft" && focused) {
    e.preventDefault();
    if (focused.expandable && focused.expanded) {
      host.postMessage({ type: "collapse", id: focused.id });
    } else if (focused.parent !== null) {
      host.setSelection(new Set([focused.parent]), focused.parent);
      host.getRowDom(focused.parent)?.el.scrollIntoView({ block: "nearest" });
    }
    return;
  }

  if ((e.key === "F2" || e.key === "Enter") && focused) {
    e.preventDefault();
    if (isWritableValueRow(focused)) {
      startInlineEdit(focused.id, "value", host);
    } else if (e.key === "Enter" && focused.expandable) {
      host.postMessage({ type: focused.expanded ? "collapse" : "expand", id: focused.id });
    } else if (e.key === "F2" && isEditableExprRow(focused)) {
      startInlineEdit(focused.id, "expr", host);
    }
    return;
  }

  if ((e.key === "Delete" || e.key === "Backspace") && selectedIds.size > 0) {
    e.preventDefault();
    const removableIds = host
      .getRows()
      .filter((r) => selectedIds.has(r.id) && isRemovableRow(r))
      .map((r) => r.id);
    if (removableIds.length > 0) {
      host.postMessage({ type: "remove", ids: removableIds });
    }
    return;
  }

  if (mod && e.key.toLowerCase() === "c" && selectedIds.size > 0) {
    e.preventDefault();
    const text = host
      .getRows()
      .filter((r) => selectedIds.has(r.id))
      .map((r) => `${r.expr} = ${formatScalarValue(r)}`)
      .join("\n");
    if (text) {
      host.postMessage({ type: "copy", text });
    }
    return;
  }

  if (mod && e.key.toLowerCase() === "g" && selectedIds.size > 0) {
    e.preventDefault();
    const exprs = host
      .getRows()
      .filter((r) => selectedIds.has(r.id) && !isLocalsGroup(r) && !isLocalRow(r) && r.plottable)
      .map((r) => r.expr);
    if (exprs.length > 0) {
      host.postMessage({ type: "addToTimeline", exprs });
    }
    return;
  }

  if (mod && e.key.toLowerCase() === "r" && selectedIds.size > 0) {
    e.preventDefault();
    const firstId = [...selectedIds][0];
    host.getRowDom(firstId)?.rateSelect?.focus();
  }
}
