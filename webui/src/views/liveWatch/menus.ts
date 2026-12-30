import type { MenuEntry } from "../../kit/ui";
import {
  ALL_OPTIONAL_COLUMNS,
  DEFAULT_COLUMN_WIDTHS,
  type WatchColumnKey,
  type WatchpointAccess,
  type WatchRowNode,
  type WebviewToHostMessage,
} from "../../shared/liveWatchProtocol";
import {
  COLUMN_LABELS,
  FORMAT_OPTIONS,
  formatScalarValue,
  isEditableExprRow,
  isLocalRow,
  isLocalsGroup,
  isRemovableRow,
  isWritableValueRow,
} from "./formatters";

const SEP: MenuEntry = { kind: "sep" };
const act = (
  label: string,
  onClick: () => void,
  opts?: { shortcut?: string; disabled?: boolean },
): MenuEntry => ({ kind: "item", label, onClick, ...opts });

export function buildHeaderMenuItems(
  columns: readonly WatchColumnKey[],
  send: (msg: WebviewToHostMessage) => void,
): MenuEntry[] {
  return [
    ...ALL_OPTIONAL_COLUMNS.map((col) => {
      const checked = columns.includes(col);
      return act(`${checked ? "✓ " : "   "}${COLUMN_LABELS[col]}`, () =>
        send({
          type: "setColumns",
          columns: checked
            ? columns.filter((c) => c !== col)
            : ALL_OPTIONAL_COLUMNS.filter((c) => c === col || columns.includes(c)),
        }),
      );
    }),
    SEP,
    act("Reset Column Widths", () =>
      send({ type: "setColumnWidths", widths: { ...DEFAULT_COLUMN_WIDTHS } }),
    ),
  ];
}

export function buildRowMenuItems(opts: {
  row: WatchRowNode;
  selectedRows: readonly WatchRowNode[];
  isStandalone: boolean;
  send: (msg: WebviewToHostMessage) => void;
  startEdit: (id: number, field: "value" | "expr") => void;
}): MenuEntry[] {
  const { row, selectedRows, isStandalone, send, startEdit } = opts;
  const isPopped = document.body.dataset.surface === "panel";
  const dockEntry = () =>
    act(isPopped ? "Dock to Bottom Panel" : "Pop Out to Editor Tab", () =>
      send({ type: isPopped ? "dockToPanel" : "popOut" }),
    );
  const items: MenuEntry[] = [];

  if (isLocalsGroup(row)) {
    if (row.expandable) {
      items.push(
        act(row.expanded ? "Collapse Locals" : "Expand Locals", () =>
          send({ type: row.expanded ? "collapse" : "expand", id: row.id }),
        ),
        SEP,
      );
    }
    if (!isStandalone) items.push(dockEntry());
    return items;
  }

  if (isWritableValueRow(row)) {
    items.push(act("Edit Value…", () => startEdit(row.id, "value"), { shortcut: "F2" }));
  }
  if (isLocalRow(row) && !row.stale) {
    items.push(act("Pin to Live Watch", () => send({ type: "pinLocal", id: row.id })));
  }
  if (isEditableExprRow(row)) {
    items.push(act("Edit Expression…", () => startEdit(row.id, "expr")));
  }
  if (row.rawHex) {
    items.push(
      SEP,
      ...FORMAT_OPTIONS.map((opt) =>
        act(
          `${row.format === opt.key ? "✓ " : "   "}Format: ${opt.label}`,
          () => send({ type: "setFormat", id: row.id, format: opt.key }),
          { shortcut: opt.short },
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
      act("Add to Timeline (HSS)", () => send({ type: "addToTimeline", exprs: plottable }), {
        shortcut: "Ctrl+G",
        disabled: plottable.length === 0,
      }),
    );
  }
  if (row.address && !isStandalone) {
    const addr = row.address;
    items.push(
      act("View in Memory", () => send({ type: "viewMemory", address: addr, name: row.expr })),
    );
    if (!isLocalRow(row)) {
      const wpAllowed = !row.bitRange && (row.size === 1 || row.size === 2 || row.size === 4);
      if (row.watchpoint) {
        items.push(
          act(`Clear Data Breakpoint (${row.watchpoint})`, () =>
            send({ type: "toggleWatchpoint", id: row.id, access: null }),
          ),
        );
      } else {
        for (const [label, access] of [
          ["Break on Write", "write"],
          ["Break on Read/Write", "readWrite"],
          ["Break on Read", "read"],
        ] as ReadonlyArray<[string, WatchpointAccess]>) {
          items.push(
            act(label, () => send({ type: "toggleWatchpoint", id: row.id, access }), {
              shortcut: wpAllowed ? "DWT" : "N/A",
              disabled: !wpAllowed,
            }),
          );
        }
      }
    }
  }

  items.push(
    SEP,
    act(
      "Copy Expression = Value",
      () => send({ type: "copy", text: `${row.expr} = ${formatScalarValue(row)}` }),
      { shortcut: "Ctrl+C" },
    ),
    act("Copy Value", () => send({ type: "copy", text: formatScalarValue(row) })),
  );
  if (row.rawHex) {
    const hex = row.rawHex;
    items.push(act("Copy Hex", () => send({ type: "copy", text: hex })));
  }
  if (row.address) {
    const addr = row.address;
    items.push(act("Copy Address", () => send({ type: "copy", text: addr })));
  }
  items.push(SEP);
  if (!isStandalone) items.push(dockEntry());
  if (!isLocalRow(row)) {
    const remIds = selectedRows.filter(isRemovableRow).map((r) => r.id);
    items.push(
      act(
        remIds.length > 1 ? `Remove ${remIds.length} Items` : "Remove",
        () => send({ type: "remove", ids: remIds }),
        { shortcut: "Del", disabled: remIds.length === 0 },
      ),
    );
  }
  return items;
}
