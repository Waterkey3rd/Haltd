import { batch, signal } from "@preact/signals";
import { useCallback, useEffect, useMemo, useRef, useState } from "preact/hooks";
import { FloatingMenu, type FloatingMenuState, KitIcon } from "../../kit/ui";
import {
  ALL_OPTIONAL_COLUMNS,
  type ColumnWidths,
  DEFAULT_COLUMN_WIDTHS,
  type HostToWebviewMessage,
  type SymbolCompletionItem,
  type TargetRunState,
  type WatchColumnKey,
  type WatchRowNode,
  type WebviewToHostMessage,
} from "../../shared/liveWatchProtocol";
import {
  COLUMN_LABELS,
  filterWatchRows,
  formatScalarValue,
  isEditableExprRow,
  isLocalRow,
  isLocalsGroup,
  isRemovableRow,
  isWritableValueRow,
} from "./formatters";
import { buildHeaderMenuItems, buildRowMenuItems } from "./menus";
import type { WatchTransport } from "./transport";
import { type RowSignalEntry, WatchRowItem } from "./WatchRow";

const ICON_PLUS = "M7 2.5V11.5M2.5 7H11.5";
const COL_LABELS: Record<"name" | "value" | WatchColumnKey, string> = {
  name: "Expression",
  value: "Value",
  ...COLUMN_LABELS,
};

function applyGridVar(cols: WatchColumnKey[], widths: ColumnWidths): void {
  const parts = (["name", "value", ...cols] as const).map((col) => {
    const w = Math.max(48, widths[col] ?? DEFAULT_COLUMN_WIDTHS[col]);
    return col === "value"
      ? `minmax(${w}px, 1.3fr)`
      : col === "name"
        ? `minmax(120px, ${w}px)`
        : `${w}px`;
  });
  document.documentElement.style.setProperty("--lw-grid-cols", parts.join(" "));
}

function rowIdFromTarget(target: EventTarget | null): number | null {
  if (!(target instanceof Element)) return null;
  const raw = target.closest<HTMLElement>(".lw-row")?.dataset.id;
  return raw ? Number(raw) : null;
}

export function LiveWatchApp({ transport }: { transport: WatchTransport }) {
  const rowSigsRef = useRef(new Map<number, RowSignalEntry>());
  const [rowOrder, setRowOrder] = useState<number[]>([]);
  const [columns, setColumns] = useState<WatchColumnKey[]>([...ALL_OPTIONAL_COLUMNS]);
  const [widths, setWidths] = useState<ColumnWidths>({ ...DEFAULT_COLUMN_WIDTHS });
  const [freshnessMs, setFreshnessMs] = useState(2500);
  const [runState, setRunState] = useState<TargetRunState>("disconnected");
  const [connected, setConnected] = useState(false);

  const [selectedIds, setSelectedIds] = useState<Set<number>>(() => new Set());
  const [focusedId, setFocusedId] = useState<number | null>(null);
  const [filterOpen, setFilterOpen] = useState(false);
  const [filterText, setFilterText] = useState("");
  const [editing, setEditing] = useState<{ id: number; field: "value" | "expr" } | null>(null);
  const [menu, setMenu] = useState<FloatingMenuState | null>(null);
  const [errorMsg, setErrorMsg] = useState<string | null>(null);
  const [revealId, setRevealId] = useState<number | null>(null);
  const [dragRootId, setDragRootId] = useState<number | null>(null);
  const [dropTargetId, setDropTargetId] = useState<number | null>(null);

  const [addText, setAddText] = useState("");
  const [completions, setCompletions] = useState<SymbolCompletionItem[]>([]);
  const [compIdx, setCompIdx] = useState(-1);
  const compReqRef = useRef(1);
  const compTimerRef = useRef<number | undefined>(undefined);
  const errTimerRef = useRef<number | undefined>(undefined);
  const tableWrapRef = useRef<HTMLDivElement>(null);
  const filterInputRef = useRef<HTMLInputElement>(null);
  const addInputRef = useRef<HTMLInputElement>(null);

  const send = useCallback((msg: WebviewToHostMessage) => transport.send(msg), [transport]);

  useEffect(() => applyGridVar(columns, widths), [columns, widths]);
  useEffect(() => {
    document.documentElement.style.setProperty("--lw-fresh-ms", `${freshnessMs}ms`);
  }, [freshnessMs]);

  useEffect(() => {
    const off = transport.onMessage((msg: HostToWebviewMessage) => {
      const map = rowSigsRef.current;
      switch (msg.type) {
        case "snapshot": {
          const keep = new Set<number>();
          batch(() => {
            for (const r of msg.rows) {
              keep.add(r.id);
              const existing = map.get(r.id);
              if (existing) existing.row.value = r;
              else map.set(r.id, { row: signal(r), freshPulse: signal(0) });
            }
            for (const id of map.keys()) if (!keep.has(id)) map.delete(id);
          });
          setRowOrder(msg.rows.map((r) => r.id));
          setColumns(msg.columns);
          setWidths(msg.widths);
          setFreshnessMs(msg.freshnessMs);
          setRunState(msg.runState);
          setConnected(msg.connected);
          break;
        }
        case "patch":
        case "metaPatch": {
          const list = msg.type === "patch" ? msg.updates : msg.rows;
          batch(() => {
            for (const u of list) {
              const entry = map.get(u.id);
              if (!entry) continue;
              const prev = entry.row.peek();
              const changed =
                msg.type === "patch" &&
                (prev.value !== u.value || prev.rawHex !== u.rawHex || prev.error !== u.error);
              entry.row.value = { ...prev, ...u };
              if (changed || u.changedOnStop) entry.freshPulse.value = entry.freshPulse.peek() + 1;
            }
          });
          setRunState(msg.runState);
          setConnected(msg.connected);
          break;
        }
        case "state":
          if (msg.runState === "running") {
            batch(() => {
              for (const entry of map.values()) {
                const cur = entry.row.peek();
                if (cur.changedOnStop) entry.row.value = { ...cur, changedOnStop: false };
              }
            });
          }
          setRunState(msg.runState);
          setConnected(msg.connected);
          setFreshnessMs(msg.freshnessMs);
          break;
        case "columns":
          setColumns(msg.columns);
          setWidths(msg.widths);
          break;
        case "columnWidths":
          setWidths(msg.widths);
          break;
        case "revealRow":
          setSelectedIds(new Set([msg.id]));
          setFocusedId(msg.id);
          setRevealId(msg.id);
          window.setTimeout(
            () =>
              tableWrapRef.current
                ?.querySelector<HTMLElement>(`.lw-row[data-id="${msg.id}"]`)
                ?.scrollIntoView({ block: "nearest" }),
            0,
          );
          window.setTimeout(() => setRevealId((cur) => (cur === msg.id ? null : cur)), 950);
          break;
        case "focusAddInput":
          addInputRef.current?.focus();
          addInputRef.current?.select();
          break;
        case "completions":
          if (msg.requestId >= compReqRef.current - 1) {
            setCompletions(msg.items);
            setCompIdx(msg.items.length > 0 ? 0 : -1);
          }
          break;
        case "actionError":
          setErrorMsg(msg.message);
          if (errTimerRef.current !== undefined) window.clearTimeout(errTimerRef.current);
          errTimerRef.current = window.setTimeout(() => setErrorMsg(null), 4000);
          break;
      }
    });
    send({ type: "ready" });
    return off;
  }, [transport, send]);

  const snapshotRows = useMemo(() => {
    const all: WatchRowNode[] = [];
    const byId = new Map<number, WatchRowNode>();
    for (const id of rowOrder) {
      const r = rowSigsRef.current.get(id)?.row.peek();
      if (r) {
        all.push(r);
        byId.set(id, r);
      }
    }
    return { all, byId, visible: filterWatchRows(all, byId, filterText) };
  }, [rowOrder, filterText]);

  const rowOfTarget = (t: EventTarget | null) => {
    const id = rowIdFromTarget(t);
    return id !== null ? rowSigsRef.current.get(id)?.row.peek() : undefined;
  };

  const handleKeyDown = (e: KeyboardEvent) => {
    const tag = (e.target as HTMLElement | null)?.tagName;
    if (editing || tag === "INPUT" || tag === "SELECT" || tag === "TEXTAREA") return;
    const mod = e.ctrlKey || e.metaKey;
    const key = e.key.toLowerCase();
    const vis = snapshotRows.visible;
    const curIdx = focusedId !== null ? vis.findIndex((r) => r.id === focusedId) : -1;
    const focused = curIdx >= 0 ? vis[curIdx] : undefined;

    if (mod && key === "f") {
      e.preventDefault();
      setFilterOpen(true);
      window.setTimeout(() => filterInputRef.current?.focus(), 0);
    } else if (!mod && (e.key === "/" || e.key === "+")) {
      e.preventDefault();
      addInputRef.current?.focus();
    } else if ((e.key === "ArrowDown" || e.key === "ArrowUp") && vis.length > 0) {
      e.preventDefault();
      const idx =
        curIdx < 0
          ? 0
          : Math.max(0, Math.min(vis.length - 1, curIdx + (e.key === "ArrowDown" ? 1 : -1)));
      const nextSel = e.shiftKey ? new Set(selectedIds) : new Set<number>();
      nextSel.add(vis[idx].id);
      setSelectedIds(nextSel);
      setFocusedId(vis[idx].id);
    } else if (e.key === "ArrowRight" && focused?.expandable && !focused.expanded) {
      e.preventDefault();
      send({ type: "expand", id: focused.id });
    } else if (e.key === "ArrowLeft" && focused) {
      e.preventDefault();
      if (focused.expandable && focused.expanded) send({ type: "collapse", id: focused.id });
      else if (focused.parent !== null) {
        setSelectedIds(new Set([focused.parent]));
        setFocusedId(focused.parent);
      }
    } else if ((e.key === "F2" || e.key === "Enter") && focused) {
      e.preventDefault();
      if (isWritableValueRow(focused)) setEditing({ id: focused.id, field: "value" });
      else if (e.key === "Enter" && focused.expandable) {
        send({ type: focused.expanded ? "collapse" : "expand", id: focused.id });
      } else if (e.key === "F2" && isEditableExprRow(focused)) {
        setEditing({ id: focused.id, field: "expr" });
      }
    } else if ((e.key === "Delete" || e.key === "Backspace") && selectedIds.size > 0) {
      e.preventDefault();
      const ids = snapshotRows.all
        .filter((r) => selectedIds.has(r.id) && isRemovableRow(r))
        .map((r) => r.id);
      if (ids.length > 0) send({ type: "remove", ids });
    } else if (mod && key === "c" && selectedIds.size > 0) {
      e.preventDefault();
      const text = snapshotRows.all
        .filter((r) => selectedIds.has(r.id))
        .map((r) => `${r.expr} = ${formatScalarValue(r)}`)
        .join("\n");
      if (text) send({ type: "copy", text });
    } else if (mod && key === "g" && selectedIds.size > 0) {
      e.preventDefault();
      const exprs = snapshotRows.all
        .filter((r) => selectedIds.has(r.id) && !isLocalsGroup(r) && !isLocalRow(r) && r.plottable)
        .map((r) => r.expr);
      if (exprs.length > 0) send({ type: "addToTimeline", exprs });
    }
  };

  const activeCols: Array<"name" | "value" | WatchColumnKey> = ["name", "value", ...columns];
  const compRect = completions.length > 0 ? addInputRef.current?.getBoundingClientRect() : null;

  return (
    <>
      {errorMsg ? (
        <div class="lw-status-banner is-error">{errorMsg}</div>
      ) : !connected ? (
        <div class="lw-status-banner">
          Offline · Static ELF symbol view (start debugging to stream live values)
        </div>
      ) : null}

      {filterOpen && (
        <div class="lw-filter-bar">
          <input
            ref={filterInputRef}
            class="lw-filter-input"
            type="search"
            value={filterText}
            placeholder="Filter expressions or types (Esc to close)…"
            onInput={(e) => setFilterText((e.target as HTMLInputElement).value)}
            onKeyDown={(e) => {
              if (e.key === "Escape") {
                e.preventDefault();
                setFilterText("");
                setFilterOpen(false);
                tableWrapRef.current?.focus();
              }
            }}
          />
        </div>
      )}

      <div
        ref={tableWrapRef}
        role="treegrid"
        aria-label="Live Watch"
        class="lw-table-wrap"
        tabIndex={0}
        onKeyDown={handleKeyDown}
        onClick={(e) => {
          const el = e.target as Element | null;
          if (el?.closest("button, select, input")) return;
          const id = rowIdFromTarget(el);
          if (id === null) return;
          tableWrapRef.current?.focus();
          setFocusedId(id);
          setSelectedIds((prev) => {
            if (!(e.ctrlKey || e.metaKey)) return new Set([id]);
            const next = new Set(prev);
            if (next.has(id)) next.delete(id);
            else next.add(id);
            return next;
          });
        }}
        onDblClick={(e) => {
          const el = e.target as Element | null;
          if (el?.closest("button, select, input")) return;
          const row = rowOfTarget(el);
          if (!row) return;
          if (el?.closest(".lw-cell-value") && isWritableValueRow(row)) {
            setEditing({ id: row.id, field: "value" });
          } else if (el?.closest(".lw-cell-name") && isEditableExprRow(row)) {
            setEditing({ id: row.id, field: "expr" });
          }
        }}
        onContextMenu={(e) => {
          const el = e.target as Element | null;
          if (el?.closest(".lw-th")) {
            e.preventDefault();
            return setMenu({
              x: e.clientX,
              y: e.clientY,
              items: buildHeaderMenuItems(columns, send),
            });
          }
          const row = rowOfTarget(el);
          if (!row) return;
          e.preventDefault();
          const sel = selectedIds.has(row.id) ? selectedIds : new Set([row.id]);
          if (!selectedIds.has(row.id)) {
            setSelectedIds(sel);
            setFocusedId(row.id);
          }
          setMenu({
            x: e.clientX,
            y: e.clientY,
            items: buildRowMenuItems({
              row,
              selectedRows: snapshotRows.all.filter((r) => sel.has(r.id)),
              isStandalone: transport.isStandalone,
              send,
              startEdit: (editId, field) => setEditing({ id: editId, field }),
            }),
          });
        }}
        onDragStart={(e) => {
          const row = rowOfTarget(e.target);
          if (!row || !isEditableExprRow(row)) return e.preventDefault();
          e.dataTransfer?.setData("text/plain", String(row.id));
          setDragRootId(row.id);
        }}
        onDragOver={(e) => {
          const row = rowOfTarget(e.target);
          if (!row || !isEditableExprRow(row) || dragRootId === null || dragRootId === row.id)
            return;
          e.preventDefault();
          setDropTargetId(row.id);
        }}
        onDrop={(e) => {
          const targetId = rowIdFromTarget(e.target);
          const fromId = dragRootId;
          setDragRootId(null);
          setDropTargetId(null);
          if (fromId === null || targetId === null || fromId === targetId) return;
          e.preventDefault();
          const roots = snapshotRows.all.filter(isEditableExprRow).map((r) => r.id);
          const fromIdx = roots.indexOf(fromId);
          const toIdx = roots.indexOf(targetId);
          if (fromIdx < 0 || toIdx < 0) return;
          const [moved] = roots.splice(fromIdx, 1);
          roots.splice(toIdx, 0, moved);
          send({ type: "reorder", rootIds: roots });
        }}
        onDragEnd={() => {
          setDragRootId(null);
          setDropTargetId(null);
        }}
      >
        <div class="lw-header">
          {activeCols.map((col) => (
            <div key={col} class="lw-th" title="Right-click to toggle columns">
              {COL_LABELS[col]}
              <button
                type="button"
                aria-label={`Resize ${COL_LABELS[col]} column`}
                class="lw-col-resizer"
                onMouseDown={(e) => {
                  e.preventDefault();
                  e.stopPropagation();
                  const startX = e.clientX;
                  const startW =
                    e.currentTarget.parentElement?.getBoundingClientRect().width ?? widths[col];
                  let latest = widths;
                  const onMove = (me: MouseEvent) => {
                    latest = {
                      ...latest,
                      [col]: Math.max(
                        54,
                        Math.min(520, Math.round(startW + (me.clientX - startX))),
                      ),
                    };
                    setWidths(latest);
                  };
                  const onUp = () => {
                    window.removeEventListener("mousemove", onMove);
                    window.removeEventListener("mouseup", onUp);
                    send({ type: "setColumnWidths", widths: latest });
                  };
                  window.addEventListener("mousemove", onMove);
                  window.addEventListener("mouseup", onUp);
                }}
              />
            </div>
          ))}
        </div>

        <div class={`lw-body${!connected ? " is-stale" : ""}`}>
          {snapshotRows.visible.map((row) => {
            const entry = rowSigsRef.current.get(row.id);
            if (!entry) return null;
            return (
              <WatchRowItem
                key={row.id}
                entry={entry}
                columns={columns}
                connected={connected}
                runState={runState}
                freshnessMs={freshnessMs}
                selected={selectedIds.has(row.id)}
                focused={focusedId === row.id}
                revealFlash={revealId === row.id}
                dropAbove={dropTargetId === row.id && dragRootId !== null && dragRootId !== row.id}
                editingField={editing?.id === row.id ? editing.field : null}
                send={send}
                onEndEdit={(commit, val) => {
                  const cur = editing;
                  setEditing(null);
                  tableWrapRef.current?.focus();
                  const text = val.trim();
                  if (commit && cur && text) {
                    if (cur.field === "value") send({ type: "write", id: cur.id, value: text });
                    else send({ type: "modify", id: cur.id, expr: text });
                  }
                }}
              />
            );
          })}
        </div>

        <div class="lw-add-row">
          <div class="lw-add-cell">
            <KitIcon path={ICON_PLUS} size={14} viewBox="0 0 14 14" class="lw-add-icon" />
            <input
              ref={addInputRef}
              class="lw-add-input"
              type="text"
              value={addText}
              placeholder="Add expression (e.g. g_motor.speed, *g_ptr, adc * 3.3 / 4096)…"
              autocomplete="off"
              spellcheck={false}
              onInput={(e) => {
                const val = (e.target as HTMLInputElement).value;
                setAddText(val);
                if (compTimerRef.current !== undefined) window.clearTimeout(compTimerRef.current);
                const q = val.trim();
                if (!q) {
                  setCompletions([]);
                  return setCompIdx(-1);
                }
                compTimerRef.current = window.setTimeout(
                  () => send({ type: "complete", requestId: compReqRef.current++, query: q }),
                  90,
                );
              }}
              onKeyDown={(e) => {
                if (e.key === "ArrowDown" && completions.length > 0) {
                  e.preventDefault();
                  setCompIdx((i) => Math.min(completions.length - 1, i + 1));
                } else if (e.key === "ArrowUp" && completions.length > 0) {
                  e.preventDefault();
                  setCompIdx((i) => Math.max(0, i - 1));
                } else if (e.key === "Tab" && completions.length > 0) {
                  e.preventDefault();
                  const pick = completions[Math.max(0, compIdx)];
                  if (pick) setAddText(pick.name);
                  setCompletions([]);
                } else if (e.key === "Enter") {
                  e.preventDefault();
                  if (completions.length > 0 && compIdx >= 0 && completions[compIdx]) {
                    setAddText(completions[compIdx].name);
                    return setCompletions([]);
                  }
                  const expr = addText.trim();
                  if (expr) {
                    send({ type: "add", expr });
                    setAddText("");
                    setCompletions([]);
                  }
                } else if (e.key === "Escape") {
                  e.preventDefault();
                  if (completions.length > 0) setCompletions([]);
                  else {
                    addInputRef.current?.blur();
                    tableWrapRef.current?.focus();
                  }
                }
              }}
              onBlur={() => window.setTimeout(() => setCompletions([]), 150)}
            />
          </div>
        </div>
      </div>

      {completions.length > 0 && compRect && (
        <div
          role="listbox"
          class="lw-completions"
          style={{
            left: `${Math.max(4, Math.min(compRect.left, window.innerWidth - 300))}px`,
            ...(window.innerHeight - compRect.bottom >= 150
              ? { top: `${compRect.bottom + 2}px` }
              : { bottom: `${window.innerHeight - compRect.top + 2}px` }),
          }}
        >
          {completions.map((item, idx) => (
            <button
              key={`${item.name}-${idx}`}
              type="button"
              role="option"
              aria-selected={idx === compIdx}
              class={`lw-comp-item${idx === compIdx ? " is-active" : ""}`}
              onMouseDown={(e) => {
                e.preventDefault();
                send({ type: "add", expr: item.name });
                setAddText("");
                setCompletions([]);
              }}
            >
              <span class="lw-comp-name">{item.name}</span>
              <span class="lw-comp-meta">
                {item.type ? `${item.type} · ${item.address}` : item.address}
              </span>
            </button>
          ))}
        </div>
      )}

      <FloatingMenu menu={menu} onClose={() => setMenu(null)} />
    </>
  );
}
