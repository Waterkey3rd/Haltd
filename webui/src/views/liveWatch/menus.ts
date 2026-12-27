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

export function buildHeaderMenuItems(
  columns: readonly WatchColumnKey[],
  send: (msg: WebviewToHostMessage) => void,
): MenuEntry[] {
  const items: MenuEntry[] = ALL_OPTIONAL_COLUMNS.map((col) => {
    const checked = columns.includes(col);
    return {
      kind: "item",
      label: `${checked ? "✓ " : "   "}${COLUMN_LABELS[col]}`,
      onClick: () => {
        const next = checked
          ? columns.filter((c) => c !== col)
          : ALL_OPTIONAL_COLUMNS.filter((c) => c === col || columns.includes(c));
        send({ type: "setColumns", columns: next });
      },
    };
  });
  items.push(
    { kind: "sep" },
    {
      kind: "item",
      label: "Reset Column Widths",
      onClick: () => send({ type: "setColumnWidths", widths: { ...DEFAULT_COLUMN_WIDTHS } }),
    },
  );
  return items;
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
  const items: MenuEntry[] = [];

  if (isLocalsGroup(row)) {
    if (row.expandable) {
      items.push(
        {
          kind: "item",
          label: row.expanded ? "Collapse Locals" : "Expand Locals",
          onClick: () => send({ type: row.expanded ? "collapse" : "expand", id: row.id }),
        },
        { kind: "sep" },
      );
    }
    if (!isStandalone) {
      items.push({
        kind: "item",
        label: isPopped ? "Dock to Bottom Panel" : "Pop Out to Editor Tab",
        onClick: () => send({ type: isPopped ? "dockToPanel" : "popOut" }),
      });
    }
    return items;
  }

  if (isWritableValueRow(row)) {
    items.push({
      kind: "item",
      label: "Edit Value…",
      shortcut: "F2",
      onClick: () => startEdit(row.id, "value"),
    });
  }
  if (isLocalRow(row) && !row.stale) {
    items.push({
      kind: "item",
      label: "Pin to Live Watch",
      onClick: () => send({ type: "pinLocal", id: row.id }),
    });
  }
  if (isEditableExprRow(row)) {
    items.push({
      kind: "item",
      label: "Edit Expression…",
      onClick: () => startEdit(row.id, "expr"),
    });
  }
  if (row.rawHex) {
    items.push({ kind: "sep" });
    for (const opt of FORMAT_OPTIONS) {
      items.push({
        kind: "item",
        label: `${row.format === opt.key ? "✓ " : "   "}Format: ${opt.label}`,
        shortcut: opt.short,
        onClick: () => send({ type: "setFormat", id: row.id, format: opt.key }),
      });
    }
  }
  if (!isLocalRow(row)) {
    const plottable = selectedRows
      .filter((r) => !isLocalsGroup(r) && !isLocalRow(r) && r.plottable)
      .map((r) => r.expr);
    items.push(
      { kind: "sep" },
      {
        kind: "item",
        label: "Add to Timeline (HSS)",
        shortcut: "Ctrl+G",
        disabled: plottable.length === 0,
        onClick: () => send({ type: "addToTimeline", exprs: plottable }),
      },
    );
  }
  if (row.address && !isStandalone) {
    const addr = row.address;
    items.push({
      kind: "item",
      label: "View in Memory",
      onClick: () => send({ type: "viewMemory", address: addr, name: row.expr }),
    });
    if (!isLocalRow(row)) {
      const wpAllowed = !row.bitRange && (row.size === 1 || row.size === 2 || row.size === 4);
      if (row.watchpoint) {
        items.push({
          kind: "item",
          label: `Clear Data Breakpoint (${row.watchpoint})`,
          onClick: () => send({ type: "toggleWatchpoint", id: row.id, access: null }),
        });
      } else {
        const accesses: Array<{ label: string; access: WatchpointAccess }> = [
          { label: "Break on Write", access: "write" },
          { label: "Break on Read/Write", access: "readWrite" },
          { label: "Break on Read", access: "read" },
        ];
        for (const a of accesses) {
          items.push({
            kind: "item",
            label: a.label,
            shortcut: wpAllowed ? "DWT" : "N/A",
            disabled: !wpAllowed,
            onClick: () => send({ type: "toggleWatchpoint", id: row.id, access: a.access }),
          });
        }
      }
    }
  }
  items.push(
    { kind: "sep" },
    {
      kind: "item",
      label: "Copy Expression = Value",
      shortcut: "Ctrl+C",
      onClick: () => send({ type: "copy", text: `${row.expr} = ${formatScalarValue(row)}` }),
    },
    {
      kind: "item",
      label: "Copy Value",
      onClick: () => send({ type: "copy", text: formatScalarValue(row) }),
    },
  );
  if (row.rawHex) {
    items.push({
      kind: "item",
      label: "Copy Hex",
      onClick: () => send({ type: "copy", text: row.rawHex! }),
    });
  }
  if (row.address) {
    items.push({
      kind: "item",
      label: "Copy Address",
      onClick: () => send({ type: "copy", text: row.address! }),
    });
  }
  items.push({ kind: "sep" });
  if (!isStandalone) {
    items.push({
      kind: "item",
      label: isPopped ? "Dock to Bottom Panel" : "Pop Out to Editor Tab",
      onClick: () => send({ type: isPopped ? "dockToPanel" : "popOut" }),
    });
  }
  if (!isLocalRow(row)) {
    const remIds = selectedRows.filter(isRemovableRow).map((r) => r.id);
    items.push({
      kind: "item",
      label: remIds.length > 1 ? `Remove ${remIds.length} Items` : "Remove",
      shortcut: "Del",
      disabled: remIds.length === 0,
      onClick: () => send({ type: "remove", ids: remIds }),
    });
  }
  return items;
}
