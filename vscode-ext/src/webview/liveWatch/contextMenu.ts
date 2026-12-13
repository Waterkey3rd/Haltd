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

export interface ContextMenuDeps {
  postMessage(message: WebviewToHostMessage): void;
  getRows(): WatchRowNode[];
  getColumns(): WatchColumnKey[];
  getSelectedIds(): ReadonlySet<number>;
  startInlineEdit(id: number, field: "value" | "expr"): void;
}

export class ContextMenuController {
  private contextMenu: HTMLElement | null = null;

  constructor(private readonly deps: ContextMenuDeps) {}

  contains(target: EventTarget | null): boolean {
    return Boolean(this.contextMenu && target instanceof Node && this.contextMenu.contains(target));
  }

  hide(): void {
    if (this.contextMenu) {
      this.contextMenu.remove();
      this.contextMenu = null;
    }
  }

  private openMenuAt(x: number, y: number, builder: (menu: HTMLElement) => void): void {
    this.hide();
    const menu = document.createElement("div");
    menu.className = "lw-context-menu";
    builder(menu);
    document.body.append(menu);
    this.contextMenu = menu;
    const rect = menu.getBoundingClientRect();
    const left = Math.min(x, Math.max(4, window.innerWidth - rect.width - 6));
    const top = Math.min(y, Math.max(4, window.innerHeight - rect.height - 6));
    menu.style.left = `${left}px`;
    menu.style.top = `${top}px`;
  }

  private addItem(
    menu: HTMLElement,
    label: string,
    shortcut: string,
    onClick: () => void,
    disabled = false,
  ): void {
    const btn = document.createElement("button");
    btn.type = "button";
    btn.className = "lw-ctx-item";
    btn.disabled = disabled;
    const l = document.createElement("span");
    l.textContent = label;
    const s = document.createElement("span");
    s.className = "lw-ctx-shortcut";
    s.textContent = shortcut;
    btn.append(l, s);
    btn.addEventListener("click", () => {
      this.hide();
      onClick();
    });
    menu.append(btn);
  }

  private addSep(menu: HTMLElement): void {
    const sep = document.createElement("div");
    sep.className = "lw-ctx-sep";
    menu.append(sep);
  }

  showHeaderMenu(x: number, y: number): void {
    const columns = this.deps.getColumns();
    this.openMenuAt(x, y, (menu) => {
      for (const col of ALL_OPTIONAL_COLUMNS) {
        const checked = columns.includes(col);
        this.addItem(menu, `${checked ? "✓ " : "   "}${COLUMN_LABELS[col]}`, "", () => {
          const next = checked
            ? columns.filter((c) => c !== col)
            : ALL_OPTIONAL_COLUMNS.filter((c) => c === col || columns.includes(c));
          this.deps.postMessage({ type: "setColumns", columns: next });
        });
      }
      this.addSep(menu);
      this.addItem(menu, "Reset Column Widths", "", () => {
        this.deps.postMessage({ type: "setColumnWidths", widths: { ...DEFAULT_COLUMN_WIDTHS } });
      });
    });
  }

  showRowMenu(row: WatchRowNode, x: number, y: number): void {
    const selectedIds = this.deps.getSelectedIds();
    const selectedRows = this.deps.getRows().filter((r) => selectedIds.has(r.id));
    const wpAllowed =
      Boolean(row.address) && !row.bitRange && (row.size === 1 || row.size === 2 || row.size === 4);

    if (isLocalsGroup(row)) {
      this.openMenuAt(x, y, (menu) => {
        if (row.expandable) {
          this.addItem(menu, row.expanded ? "Collapse Locals" : "Expand Locals", "", () =>
            this.deps.postMessage({ type: row.expanded ? "collapse" : "expand", id: row.id }),
          );
          this.addSep(menu);
        }
        const isPopped = document.body.dataset.surface === "panel";
        this.addItem(menu, isPopped ? "Dock to Bottom Panel" : "Pop Out to Editor Tab", "", () =>
          this.deps.postMessage({ type: isPopped ? "dockToPanel" : "popOut" }),
        );
      });
      return;
    }

    this.openMenuAt(x, y, (menu) => {
      if (isWritableValueRow(row)) {
        this.addItem(menu, "Edit Value…", "F2", () => this.deps.startInlineEdit(row.id, "value"));
      }
      if (isLocalRow(row) && !row.stale) {
        this.addItem(menu, "Pin to Live Watch", "", () =>
          this.deps.postMessage({ type: "pinLocal", id: row.id }),
        );
      }
      if (isEditableExprRow(row)) {
        this.addItem(menu, "Edit Expression…", "", () => this.deps.startInlineEdit(row.id, "expr"));
      }
      if (row.rawHex) {
        this.addSep(menu);
        for (const opt of FORMAT_OPTIONS) {
          this.addItem(
            menu,
            `${row.format === opt.key ? "✓ " : "   "}Format: ${opt.label}`,
            opt.short,
            () => this.deps.postMessage({ type: "setFormat", id: row.id, format: opt.key }),
          );
        }
      }
      if (!isLocalRow(row)) {
        this.addSep(menu);
        const plottable = selectedRows
          .filter((r) => !isLocalsGroup(r) && !isLocalRow(r) && r.plottable)
          .map((r) => r.expr);
        this.addItem(
          menu,
          "Add to Timeline (HSS)",
          "Ctrl+G",
          () => this.deps.postMessage({ type: "addToTimeline", exprs: plottable }),
          plottable.length === 0,
        );
      }

      if (row.address) {
        const addr = row.address;
        this.addItem(menu, "View in Memory", "", () =>
          this.deps.postMessage({ type: "viewMemory", address: addr, name: row.expr }),
        );
        if (!isLocalRow(row)) {
          if (row.watchpoint) {
            this.addItem(menu, `Clear Data Breakpoint (${row.watchpoint})`, "", () =>
              this.deps.postMessage({ type: "toggleWatchpoint", id: row.id, access: null }),
            );
          } else {
            const accesses: Array<{ label: string; access: WatchpointAccess }> = [
              { label: "Break on Write", access: "write" },
              { label: "Break on Read/Write", access: "readWrite" },
              { label: "Break on Read", access: "read" },
            ];
            for (const item of accesses) {
              this.addItem(
                menu,
                item.label,
                wpAllowed ? "DWT" : "N/A",
                () =>
                  this.deps.postMessage({
                    type: "toggleWatchpoint",
                    id: row.id,
                    access: item.access,
                  }),
                !wpAllowed,
              );
            }
          }
        }
      }

      this.addSep(menu);
      this.addItem(menu, "Copy Expression = Value", "Ctrl+C", () =>
        this.deps.postMessage({ type: "copy", text: `${row.expr} = ${formatScalarValue(row)}` }),
      );
      this.addItem(menu, "Copy Value", "", () =>
        this.deps.postMessage({ type: "copy", text: formatScalarValue(row) }),
      );
      if (row.rawHex) {
        const hex = row.rawHex;
        this.addItem(menu, "Copy Hex", "", () =>
          this.deps.postMessage({ type: "copy", text: hex }),
        );
      }
      if (row.address) {
        const addr = row.address;
        this.addItem(menu, "Copy Address", "", () =>
          this.deps.postMessage({ type: "copy", text: addr }),
        );
      }

      this.addSep(menu);
      const isPopped = document.body.dataset.surface === "panel";
      this.addItem(menu, isPopped ? "Dock to Bottom Panel" : "Pop Out to Editor Tab", "", () =>
        this.deps.postMessage({ type: isPopped ? "dockToPanel" : "popOut" }),
      );
      if (!isLocalRow(row)) {
        const removableIds = selectedRows.filter((r) => isRemovableRow(r)).map((r) => r.id);
        this.addItem(
          menu,
          removableIds.length > 1 ? `Remove ${removableIds.length} Items` : "Remove",
          "Del",
          () => this.deps.postMessage({ type: "remove", ids: removableIds }),
          removableIds.length === 0,
        );
      }
    });
  }
}
