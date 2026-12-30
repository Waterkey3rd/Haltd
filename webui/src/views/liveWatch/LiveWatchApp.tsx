import { useEffect, useMemo, useRef, useState } from "preact/hooks";
import { FloatingMenu, type FloatingMenuState, KitIcon, type MenuEntry } from "../../kit/ui";
import {
  ALL_OPTIONAL_COLUMNS,
  type ColumnWidths,
  DEFAULT_COLUMN_WIDTHS,
  type SymbolCompletionItem,
  type WatchColumnKey,
  type WatchpointAccess,
  type WatchRowNode,
} from "../../shared/liveWatchProtocol";
import {
  COLUMN_LABELS,
  FORMAT_OPTIONS,
  filterWatchRows,
  formatScalarValue,
  isEditableExprRow,
  isLocalRow,
  isLocalsGroup,
  isRemovableRow,
  isWritableValueRow,
} from "./formatters";
import { WatchRowItem } from "./WatchRow";
import type { WatchStore } from "./watchStore";

const ICON_PLUS = "M7 2.5V11.5M2.5 7H11.5";
const COL_LABELS: Record<"name" | "value" | WatchColumnKey, string> = {
  name: "Expression",
  value: "Value",
  ...COLUMN_LABELS,
};
const SEP: MenuEntry = { kind: "sep" };
const act = (
  label: string,
  onClick: () => void,
  opts?: { shortcut?: string; disabled?: boolean },
): MenuEntry => ({ kind: "item", label, onClick, ...opts });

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

function buildRowMenu(
  store: WatchStore,
  row: WatchRowNode,
  selectedRows: readonly WatchRowNode[],
  startEdit: (id: number, field: "value" | "expr") => void,
): MenuEntry[] {
  const isPopped = document.body.dataset.surface === "panel";
  const dockEntry = () =>
    act(isPopped ? "Dock to Bottom Panel" : "Pop Out to Editor Tab", () =>
      isPopped ? store.dockToPanel() : store.popOut(),
    );
  const items: MenuEntry[] = [];
  if (isLocalsGroup(row)) {
    if (row.expandable) {
      items.push(
        act(row.expanded ? "Collapse Locals" : "Expand Locals", () =>
          row.expanded ? store.collapse(row.id) : store.expand(row.id),
        ),
        SEP,
      );
    }
    if (!store.isStandalone) items.push(dockEntry());
    return items;
  }
  if (isWritableValueRow(row))
    items.push(act("Edit Value…", () => startEdit(row.id, "value"), { shortcut: "F2" }));
  if (isEditableExprRow(row)) items.push(act("Edit Expression…", () => startEdit(row.id, "expr")));
  if (row.rawHex) {
    items.push(
      SEP,
      ...FORMAT_OPTIONS.map((opt) =>
        act(
          `${row.format === opt.key ? "✓ " : "   "}Format: ${opt.label}`,
          () => store.setFormat(row.id, opt.key),
          {
            shortcut: opt.short,
          },
        ),
      ),
    );
  }
  if (!isLocalRow(row)) {
    const plottable = selectedRows
      .filter((r) => !isLocalsGroup(r) && !isLocalRow(r) && r.plottable)
      .map((r) => r.expr);
    items.push(
      SEP,
      act("Add to Timeline (HSS)", () => store.addToTimeline(plottable), {
        shortcut: "Ctrl+G",
        disabled: plottable.length === 0,
      }),
    );
  }
  if (row.address && !store.isStandalone) {
    const addr = row.address;
    items.push(act("View in Memory", () => store.viewMemory(addr, row.expr)));
    if (!isLocalRow(row)) {
      const wpOk = !row.bitRange && (row.size === 1 || row.size === 2 || row.size === 4);
      if (row.watchpoint) {
        items.push(
          act(`Clear Data Breakpoint (${row.watchpoint})`, () =>
            store.toggleWatchpoint(row.id, null),
          ),
        );
      } else {
        for (const [label, access] of [
          ["Break on Write", "write"],
          ["Break on Read/Write", "readWrite"],
          ["Break on Read", "read"],
        ] as ReadonlyArray<[string, WatchpointAccess]>) {
          items.push(
            act(label, () => store.toggleWatchpoint(row.id, access), {
              shortcut: wpOk ? "DWT" : "N/A",
              disabled: !wpOk,
            }),
          );
        }
      }
    }
  }
  items.push(
    SEP,
    act("Copy Expression = Value", () => store.copy(`${row.expr} = ${formatScalarValue(row)}`), {
      shortcut: "Ctrl+C",
    }),
    act("Copy Value", () => store.copy(formatScalarValue(row))),
  );
  if (row.rawHex) items.push(act("Copy Hex", () => store.copy(row.rawHex!)));
  if (row.address) items.push(act("Copy Address", () => store.copy(row.address!)));
  items.push(SEP);
  if (!store.isStandalone) items.push(dockEntry());
  if (!isLocalRow(row)) {
    const remIds = selectedRows.filter(isRemovableRow).map((r) => r.id);
    items.push(
      act(
        remIds.length > 1 ? `Remove ${remIds.length} Items` : "Remove",
        () => store.remove(remIds),
        {
          shortcut: "Del",
          disabled: remIds.length === 0,
        },
      ),
    );
  }
  return items;
}

export function LiveWatchApp({ store }: { store: WatchStore }) {
  const rowOrder = store.rowOrder.value;
  const columns = store.columns.value;
  const widths = store.widths.value;
  const runState = store.runState.value;
  const connected = store.connected.value;
  const errorMsg = store.errorMsg.value;
  const revealId = store.revealId.value;
  const focusAddSeq = store.focusAddSeq.value;

  const [selectedIds, setSelectedIds] = useState<Set<number>>(() => new Set());
  const [focusedId, setFocusedId] = useState<number | null>(null);
  const [filterOpen, setFilterOpen] = useState(false);
  const [filterText, setFilterText] = useState("");
  const [editing, setEditing] = useState<{ id: number; field: "value" | "expr" } | null>(null);
  const [menu, setMenu] = useState<FloatingMenuState | null>(null);
  const [dragRootId, setDragRootId] = useState<number | null>(null);
  const [dropTargetId, setDropTargetId] = useState<number | null>(null);
  const [addText, setAddText] = useState("");
  const [completions, setCompletions] = useState<SymbolCompletionItem[]>([]);
  const [compIdx, setCompIdx] = useState(-1);

  const compReqRef = useRef(1);
  const compTimerRef = useRef<number | undefined>(undefined);
  const tableWrapRef = useRef<HTMLDivElement>(null);
  const filterInputRef = useRef<HTMLInputElement>(null);
  const addInputRef = useRef<HTMLInputElement>(null);

  useEffect(() => applyGridVar(columns, widths), [columns, widths]);
  useEffect(() => {
    document.documentElement.style.setProperty("--lw-fresh-ms", `${store.freshnessMs}ms`);
  }, [store.freshnessMs]);
  useEffect(() => {
    if (focusAddSeq > 0) {
      addInputRef.current?.focus();
      addInputRef.current?.select();
    }
  }, [focusAddSeq]);
  useEffect(() => {
    if (revealId === null) return;
    setSelectedIds(new Set([revealId]));
    setFocusedId(revealId);
    tableWrapRef.current
      ?.querySelector<HTMLElement>(`.lw-row[data-id="${revealId}"]`)
      ?.scrollIntoView({ block: "nearest" });
  }, [revealId]);

  const snapshotRows = useMemo(() => {
    const all: WatchRowNode[] = [];
    const byId = new Map<number, WatchRowNode>();
    for (const id of rowOrder) {
      const r = store.rowSigs.get(id)?.row.peek();
      if (r) {
        all.push(r);
        byId.set(id, r);
      }
    }
    return { all, byId, visible: filterWatchRows(all, byId, filterText) };
  }, [store, rowOrder, filterText]);

  const rowOfTarget = (t: EventTarget | null) => {
    const id = rowIdFromTarget(t);
    return id !== null ? store.rowSigs.get(id)?.row.peek() : undefined;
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
      store.expand(focused.id);
    } else if (e.key === "ArrowLeft" && focused) {
      e.preventDefault();
      if (focused.expandable && focused.expanded) store.collapse(focused.id);
      else if (focused.parent !== null) {
        setSelectedIds(new Set([focused.parent]));
        setFocusedId(focused.parent);
      }
    } else if ((e.key === "F2" || e.key === "Enter") && focused) {
      e.preventDefault();
      if (isWritableValueRow(focused)) setEditing({ id: focused.id, field: "value" });
      else if (e.key === "Enter" && focused.expandable) {
        if (focused.expanded) store.collapse(focused.id);
        else store.expand(focused.id);
      } else if (e.key === "F2" && isEditableExprRow(focused))
        setEditing({ id: focused.id, field: "expr" });
    } else if ((e.key === "Delete" || e.key === "Backspace") && selectedIds.size > 0) {
      e.preventDefault();
      const ids = snapshotRows.all
        .filter((r) => selectedIds.has(r.id) && isRemovableRow(r))
        .map((r) => r.id);
      if (ids.length > 0) store.remove(ids);
    } else if (mod && key === "c" && selectedIds.size > 0) {
      e.preventDefault();
      const text = snapshotRows.all
        .filter((r) => selectedIds.has(r.id))
        .map((r) => `${r.expr} = ${formatScalarValue(r)}`)
        .join("\n");
      if (text) store.copy(text);
    } else if (mod && key === "g" && selectedIds.size > 0) {
      e.preventDefault();
      const exprs = snapshotRows.all
        .filter((r) => selectedIds.has(r.id) && !isLocalsGroup(r) && !isLocalRow(r) && r.plottable)
        .map((r) => r.expr);
      if (exprs.length > 0) store.addToTimeline(exprs);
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
          if (el?.closest(".lw-cell-value") && isWritableValueRow(row))
            setEditing({ id: row.id, field: "value" });
          else if (el?.closest(".lw-cell-name") && isEditableExprRow(row))
            setEditing({ id: row.id, field: "expr" });
        }}
        onContextMenu={(e) => {
          const el = e.target as Element | null;
          if (el?.closest(".lw-th")) {
            e.preventDefault();
            return setMenu({
              x: e.clientX,
              y: e.clientY,
              items: [
                ...ALL_OPTIONAL_COLUMNS.map((col) => {
                  const checked = columns.includes(col);
                  return act(`${checked ? "✓ " : "   "}${COLUMN_LABELS[col]}`, () =>
                    store.setColumns(
                      checked
                        ? columns.filter((c) => c !== col)
                        : ALL_OPTIONAL_COLUMNS.filter((c) => c === col || columns.includes(c)),
                    ),
                  );
                }),
                SEP,
                act("Reset Column Widths", () => store.setWidths({ ...DEFAULT_COLUMN_WIDTHS })),
              ],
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
            items: buildRowMenu(
              store,
              row,
              snapshotRows.all.filter((r) => sel.has(r.id)),
              (editId, field) => setEditing({ id: editId, field }),
            ),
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
          store.reorder(roots);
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
                    store.widths.value = latest;
                  };
                  const onUp = () => {
                    window.removeEventListener("mousemove", onMove);
                    window.removeEventListener("mouseup", onUp);
                    store.setWidths(latest);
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
            const entry = store.rowSigs.get(row.id);
            if (!entry) return null;
            return (
              <WatchRowItem
                key={row.id}
                store={store}
                entry={entry}
                columns={columns}
                connected={connected}
                runState={runState}
                selected={selectedIds.has(row.id)}
                focused={focusedId === row.id}
                revealFlash={revealId === row.id}
                dropAbove={dropTargetId === row.id && dragRootId !== null && dragRootId !== row.id}
                editingField={editing?.id === row.id ? editing.field : null}
                onEndEdit={(commit, val) => {
                  const cur = editing;
                  setEditing(null);
                  tableWrapRef.current?.focus();
                  const text = val.trim();
                  if (commit && cur && text) {
                    if (cur.field === "value") store.write(cur.id, text);
                    else store.modify(cur.id, text);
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
                const seq = compReqRef.current++;
                compTimerRef.current = window.setTimeout(() => {
                  void store
                    .complete(q)
                    .then((items) => {
                      if (seq >= compReqRef.current - 1) {
                        setCompletions(items);
                        setCompIdx(items.length > 0 ? 0 : -1);
                      }
                    })
                    .catch(() => {});
                }, 90);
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
                  if (completions[Math.max(0, compIdx)])
                    setAddText(completions[Math.max(0, compIdx)].name);
                  setCompletions([]);
                } else if (e.key === "Enter") {
                  e.preventDefault();
                  if (completions.length > 0 && compIdx >= 0 && completions[compIdx]) {
                    setAddText(completions[compIdx].name);
                    return setCompletions([]);
                  }
                  const expr = addText.trim();
                  if (expr) {
                    store.add(expr);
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
                store.add(item.name);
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
