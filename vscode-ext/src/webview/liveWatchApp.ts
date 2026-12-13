import "./liveWatchApp.css";
import {
  ALL_OPTIONAL_COLUMNS,
  DEFAULT_COLUMN_WIDTHS,
  type ColumnWidths,
  type HostToWebviewMessage,
  type TargetRunState,
  type WatchColumnKey,
  type WatchRowNode,
  type WebviewToHostMessage,
} from "../shared/liveWatchProtocol";
import { AddInputController } from "./liveWatch/completions";
import { ContextMenuController } from "./liveWatch/contextMenu";
import { filterWatchRows, ROW_HEIGHT_PX, VIEWPORT_OVERSCAN_PX } from "./liveWatch/formatters";
import { svgPlus } from "./liveWatch/icons";
import {
  handleTableKeyDown,
  renderHeaderColumns,
  startInlineEdit,
  wireBodyDelegation,
  type TableInteractionHost,
} from "./liveWatch/interactions";
import {
  createRowDom,
  updateRowDom,
  updateRowFreshness,
  type RowDom,
  type RowRenderEnv,
} from "./liveWatch/rowRenderer";

declare function acquireVsCodeApi(): {
  postMessage(message: WebviewToHostMessage): void;
  getState<T>(): T | undefined;
  setState<T>(state: T): void;
};

const vscode = acquireVsCodeApi();

class LiveWatchApp {
  private rows: WatchRowNode[] = [];
  private byId = new Map<number, WatchRowNode>();
  private columns: WatchColumnKey[] = [...ALL_OPTIONAL_COLUMNS];
  private widths: ColumnWidths = { ...DEFAULT_COLUMN_WIDTHS };
  private freshnessMs = 2500;
  private runState: TargetRunState = "disconnected";
  private connected = false;

  private selectedIds = new Set<number>();
  private focusedId: number | null = null;
  private renderedSelectedIds = new Set<number>();
  private renderedFocusedId: number | null = null;
  private filterText = "";
  private editing: { id: number; field: "value" | "expr" } | null = null;

  private errorMessage: string | null = null;
  private errorTimer: number | undefined;

  private readonly rowDoms = new Map<number, RowDom>();
  private renderedColumnsKey = "";
  private visibleOrder: WatchRowNode[] = [];
  private readonly visibleIndexById = new Map<number, number>();

  private rafPending = false;
  private statusDirty = false;
  private gridColsDirty = false;
  private bodyDirty = false;
  private freshnessAllDirty = false;
  private pendingRevealId: number | null = null;
  private readonly dirtyRowIds = new Set<number>();
  private readonly freshRowIds = new Set<number>();
  private lastBannerKey = "";
  private lastStale = false;

  private statusBanner!: HTMLElement;
  private filterBar!: HTMLElement;
  private filterInput!: HTMLInputElement;
  private tableWrap!: HTMLElement;
  private headerEl!: HTMLElement;
  private bodyEl!: HTMLElement;
  private addInput!: HTMLInputElement;
  private compPopup!: HTMLElement;
  private addController!: AddInputController;
  private menuController!: ContextMenuController;
  private interactionHost!: TableInteractionHost;

  constructor(root: HTMLElement) {
    this.menuController = new ContextMenuController({
      postMessage: (m) => vscode.postMessage(m),
      getRows: () => this.rows,
      getColumns: () => this.columns,
      getSelectedIds: () => this.selectedIds,
      startInlineEdit: (id, field) => startInlineEdit(id, field, this.interactionHost),
    });
    this.buildShell(root);
    this.wireGlobalEvents();
    vscode.postMessage({ type: "ready" });
  }

  private renderEnv(): RowRenderEnv {
    return {
      columns: this.columns,
      connected: this.connected,
      runState: this.runState,
      freshnessMs: this.freshnessMs,
      editing: this.editing,
    };
  }

  private buildShell(root: HTMLElement): void {
    this.statusBanner = document.createElement("div");
    this.statusBanner.className = "lw-status-banner";
    this.statusBanner.hidden = true;

    this.filterBar = document.createElement("div");
    this.filterBar.className = "lw-filter-bar";
    this.filterBar.hidden = true;
    this.filterInput = document.createElement("input");
    this.filterInput.className = "lw-filter-input";
    this.filterInput.type = "search";
    this.filterInput.placeholder = "Filter expressions or types (Esc to close)…";
    this.filterInput.addEventListener("input", () => {
      this.filterText = this.filterInput.value;
      this.bodyDirty = true;
      this.scheduleRender();
    });
    this.filterInput.addEventListener("keydown", (e) => {
      if (e.key === "Escape") {
        e.preventDefault();
        this.filterText = "";
        this.filterInput.value = "";
        this.filterBar.hidden = true;
        this.bodyDirty = true;
        this.scheduleRender();
        this.tableWrap.focus();
      }
    });
    this.filterBar.append(this.filterInput);

    this.tableWrap = document.createElement("div");
    this.tableWrap.className = "lw-table-wrap";
    this.tableWrap.tabIndex = 0;

    this.headerEl = document.createElement("div");
    this.headerEl.className = "lw-header";

    this.bodyEl = document.createElement("div");
    this.bodyEl.className = "lw-body";

    const addRow = document.createElement("div");
    addRow.className = "lw-add-row";
    const addCell = document.createElement("div");
    addCell.className = "lw-add-cell";
    const plus = svgPlus();
    plus.classList.add("lw-add-icon");
    this.addInput = document.createElement("input");
    this.addInput.className = "lw-add-input";
    this.addInput.type = "text";
    this.addInput.placeholder = "Add expression (e.g. g_motor.speed, *g_ptr, adc * 3.3 / 4096)…";
    this.addInput.autocomplete = "off";
    this.addInput.spellcheck = false;
    addCell.append(plus, this.addInput);
    addRow.append(addCell);

    this.compPopup = document.createElement("div");
    this.compPopup.className = "lw-completions";
    this.compPopup.hidden = true;

    this.tableWrap.append(this.headerEl, this.bodyEl, addRow);
    root.append(this.statusBanner, this.filterBar, this.tableWrap, this.compPopup);

    this.interactionHost = {
      tableWrap: this.tableWrap,
      headerEl: this.headerEl,
      bodyEl: this.bodyEl,
      addInput: this.addInput,
      postMessage: (m) => vscode.postMessage(m),
      getActiveColumns: () => this.activeColumnList(),
      setColumnWidth: (col, w) => {
        this.widths[col] = w;
      },
      getWidthsPayload: () => this.widths,
      showHeaderContextMenu: (x, y) => this.menuController.showHeaderMenu(x, y),
      showRowContextMenu: (row, x, y) => this.menuController.showRowMenu(row, x, y),
      getRows: () => this.rows,
      getById: (id) => this.byId.get(id),
      getRowDom: (id) => this.rowDoms.get(id),
      getSelectedIds: () => this.selectedIds,
      setSelection: (ids, focusedId) => {
        this.selectedIds = ids;
        this.focusedId = focusedId;
        this.updateSelectionStyles();
      },
      getFocusedId: () => this.focusedId,
      getVisibleRows: () => (this.bodyDirty ? this.filteredRows() : this.visibleOrder),
      openFilter: () => {
        this.filterBar.hidden = false;
        this.filterInput.focus();
        this.filterInput.select();
      },
      getEditing: () => this.editing,
      setEditing: (next) => {
        this.editing = next;
      },
      scheduleGridResize: () => {
        this.gridColsDirty = true;
        this.scheduleRender();
      },
      refreshRowAfterEdit: (id) => {
        const latest = this.byId.get(id);
        const latestDom = this.rowDoms.get(id);
        if (latest && latestDom) {
          updateRowDom(latest, latestDom, false, true, true, this.renderEnv());
        }
      },
    };

    this.addController = new AddInputController({
      addInput: this.addInput,
      compPopup: this.compPopup,
      postMessage: (m) => vscode.postMessage(m),
      onBlurToTable: () => this.tableWrap.focus(),
    });
    wireBodyDelegation(this.interactionHost);
    this.applyGridColumns();
    renderHeaderColumns(this.interactionHost);
  }

  private wireGlobalEvents(): void {
    window.addEventListener("message", (event) => {
      this.onHostMessage(event.data as HostToWebviewMessage);
    });

    window.addEventListener("mousedown", (e) => {
      if (!this.menuController.contains(e.target)) {
        this.menuController.hide();
      }
    });
    window.addEventListener("resize", () => {
      this.menuController.hide();
      this.addController.hide();
    });

    this.tableWrap.addEventListener("keydown", (e) => handleTableKeyDown(e, this.interactionHost));
  }

  private scheduleRender(): void {
    if (this.rafPending) {
      return;
    }
    this.rafPending = true;
    requestAnimationFrame(() => this.flushRender());
  }

  private flushRender(): void {
    this.rafPending = false;

    if (this.gridColsDirty) {
      this.gridColsDirty = false;
      this.applyGridColumns();
    }
    if (this.statusDirty) {
      this.statusDirty = false;
      this.renderStatusBanner();
    }

    const needViewport = this.bodyDirty || this.dirtyRowIds.size > 0 || this.freshnessAllDirty;
    const scrollTop = needViewport ? this.tableWrap.scrollTop : 0;
    const viewHeight = needViewport ? this.tableWrap.clientHeight : 0;
    const env = this.renderEnv();

    if (this.bodyDirty) {
      this.bodyDirty = false;
      this.dirtyRowIds.clear();
      this.reconcileBody(scrollTop, viewHeight, env);
      this.freshRowIds.clear();
      this.freshnessAllDirty = false;
    } else {
      if (this.dirtyRowIds.size > 0) {
        for (const id of this.dirtyRowIds) {
          const row = this.byId.get(id);
          const dom = this.rowDoms.get(id);
          if (row && dom) {
            const triggerFresh = this.freshRowIds.has(id);
            const near = this.isRowNearViewport(id, scrollTop, viewHeight);
            updateRowDom(row, dom, triggerFresh, near, false, env);
          }
        }
        this.dirtyRowIds.clear();
        this.freshRowIds.clear();
      }
      if (this.freshnessAllDirty) {
        this.freshnessAllDirty = false;
        for (const row of this.visibleOrder) {
          const dom = this.rowDoms.get(row.id);
          if (dom) {
            const near = this.isRowNearViewport(row.id, scrollTop, viewHeight);
            updateRowFreshness(row, dom, near, env);
          }
        }
      }
    }

    if (this.pendingRevealId !== null) {
      const revealId = this.pendingRevealId;
      this.pendingRevealId = null;
      const dom = this.rowDoms.get(revealId);
      if (dom) {
        dom.el.scrollIntoView({ block: "nearest" });
        dom.el.classList.remove("is-reveal-flash");
        void dom.el.offsetWidth;
        dom.el.classList.add("is-reveal-flash");
      }
    }
  }

  private onHostMessage(msg: HostToWebviewMessage): void {
    switch (msg.type) {
      case "snapshot": {
        const colsChanged = msg.columns.join(",") !== this.columns.join(",");
        this.rows = msg.rows;
        this.byId = new Map(msg.rows.map((r) => [r.id, r]));
        this.columns = msg.columns;
        this.widths = msg.widths;
        this.freshnessMs = msg.freshnessMs;
        this.runState = msg.runState;
        this.connected = msg.connected;
        this.applyFreshnessVar();
        if (colsChanged) {
          renderHeaderColumns(this.interactionHost);
        }
        this.gridColsDirty = true;
        this.statusDirty = true;
        this.bodyDirty = true;
        this.scheduleRender();
        break;
      }
      case "patch":
        this.runState = msg.runState;
        this.connected = msg.connected;
        this.statusDirty = true;
        for (const u of msg.updates) {
          const row = this.byId.get(u.id);
          if (!row) continue;
          const valueChanged =
            row.value !== u.value || row.rawHex !== u.rawHex || row.error !== u.error;
          row.value = u.value;
          row.rawHex = u.rawHex;
          row.address = u.address;
          row.error = u.error;
          row.prevValue = u.prevValue;
          row.prevRawHex = u.prevRawHex;
          row.lastChangedAtMs = u.lastChangedAtMs;
          row.elapsedMs = u.elapsedMs;
          row.changedOnStop = u.changedOnStop;
          this.dirtyRowIds.add(u.id);
          if (valueChanged || u.changedOnStop) {
            this.freshRowIds.add(u.id);
          }
        }
        this.scheduleRender();
        break;
      case "metaPatch":
        this.runState = msg.runState;
        this.connected = msg.connected;
        this.statusDirty = true;
        for (const updated of msg.rows) {
          const existing = this.byId.get(updated.id);
          if (existing) {
            Object.assign(existing, updated);
            this.dirtyRowIds.add(updated.id);
            if (updated.changedOnStop) {
              this.freshRowIds.add(updated.id);
            }
          }
        }
        this.scheduleRender();
        break;
      case "state":
        this.runState = msg.runState;
        this.connected = msg.connected;
        this.freshnessMs = msg.freshnessMs;
        if (msg.runState === "running") {
          for (const row of this.rows) {
            row.changedOnStop = false;
          }
        }
        this.applyFreshnessVar();
        this.statusDirty = true;
        this.freshnessAllDirty = true;
        this.scheduleRender();
        break;
      case "columns":
        this.columns = msg.columns;
        this.widths = msg.widths;
        renderHeaderColumns(this.interactionHost);
        this.gridColsDirty = true;
        this.bodyDirty = true;
        this.scheduleRender();
        break;
      case "columnWidths":
        this.widths = msg.widths;
        this.gridColsDirty = true;
        this.scheduleRender();
        break;
      case "revealRow":
        this.selectedIds = new Set([msg.id]);
        this.focusedId = msg.id;
        this.updateSelectionStyles();
        this.pendingRevealId = msg.id;
        this.scheduleRender();
        break;
      case "focusAddInput":
        this.addController.focus(true);
        break;
      case "completions":
        this.addController.applyCompletions(msg.requestId, msg.items);
        break;
      case "actionError":
        this.errorMessage = msg.message;
        this.statusDirty = true;
        this.scheduleRender();
        if (this.errorTimer !== undefined) {
          window.clearTimeout(this.errorTimer);
        }
        this.errorTimer = window.setTimeout(() => {
          this.errorMessage = null;
          this.statusDirty = true;
          this.scheduleRender();
        }, 4000);
        break;
    }
  }

  private applyFreshnessVar(): void {
    document.documentElement.style.setProperty("--lw-fresh-ms", `${this.freshnessMs}ms`);
  }

  private activeColumnList(): Array<"name" | "value" | WatchColumnKey> {
    return ["name", "value", ...this.columns];
  }

  private applyGridColumns(): void {
    const parts = this.activeColumnList().map((col) => {
      const w = Math.max(48, this.widths[col] ?? DEFAULT_COLUMN_WIDTHS[col]);
      if (col === "value") {
        return `minmax(${w}px, 1.3fr)`;
      }
      if (col === "name") {
        return `minmax(120px, ${w}px)`;
      }
      return `${w}px`;
    });
    document.documentElement.style.setProperty("--lw-grid-cols", parts.join(" "));
  }

  private renderStatusBanner(): void {
    const mode = this.errorMessage
      ? `err:${this.errorMessage}`
      : !this.connected
        ? "disc"
        : "ok";
    if (this.lastStale !== !this.connected) {
      this.lastStale = !this.connected;
      this.bodyEl.classList.toggle("is-stale", this.lastStale);
    }
    if (mode === this.lastBannerKey) {
      return;
    }
    this.lastBannerKey = mode;

    if (this.errorMessage) {
      this.statusBanner.hidden = false;
      this.statusBanner.className = "lw-status-banner is-error";
      this.statusBanner.textContent = this.errorMessage;
      return;
    }
    this.statusBanner.className = "lw-status-banner";
    if (!this.connected) {
      this.statusBanner.hidden = false;
      this.statusBanner.textContent =
        "Offline · Static ELF symbol view (start debugging to stream live values)";
    } else {
      this.statusBanner.hidden = true;
      this.statusBanner.textContent = "";
    }
  }

  private filteredRows(): WatchRowNode[] {
    return filterWatchRows(this.rows, this.byId, this.filterText);
  }

  private isRowNearViewport(id: number, scrollTop: number, viewHeight: number): boolean {
    if (viewHeight <= 0) {
      return true;
    }
    const idx = this.visibleIndexById.get(id);
    if (idx === undefined) {
      return false;
    }
    const rowTop = idx * ROW_HEIGHT_PX;
    return (
      rowTop + ROW_HEIGHT_PX >= scrollTop - VIEWPORT_OVERSCAN_PX &&
      rowTop <= scrollTop + viewHeight + VIEWPORT_OVERSCAN_PX
    );
  }

  private reconcileBody(scrollTop: number, viewHeight: number, env: RowRenderEnv): void {
    const colsKey = this.columns.join(",");
    if (this.renderedColumnsKey !== colsKey) {
      this.renderedColumnsKey = colsKey;
      this.rowDoms.clear();
      this.renderedSelectedIds.clear();
      this.renderedFocusedId = null;
      this.bodyEl.replaceChildren();
    }

    const visible = this.filteredRows();
    this.visibleOrder = visible;
    this.visibleIndexById.clear();
    for (let i = 0; i < visible.length; i++) {
      this.visibleIndexById.set(visible[i].id, i);
    }

    for (const [id, dom] of this.rowDoms.entries()) {
      if (!this.visibleIndexById.has(id)) {
        dom.el.remove();
        this.rowDoms.delete(id);
        this.renderedSelectedIds.delete(id);
        if (this.renderedFocusedId === id) {
          this.renderedFocusedId = null;
        }
      }
    }

    for (let i = 0; i < visible.length; i++) {
      const row = visible[i];
      const near = this.isRowNearViewport(row.id, scrollTop, viewHeight);
      let dom = this.rowDoms.get(row.id);
      if (!dom) {
        dom = createRowDom(row, near, env);
        this.rowDoms.set(row.id, dom);
      } else {
        const triggerFresh = this.freshRowIds.has(row.id) || this.freshnessAllDirty;
        updateRowDom(row, dom, triggerFresh, near, true, env);
      }
      if (this.bodyEl.children[i] !== dom.el) {
        this.bodyEl.insertBefore(dom.el, this.bodyEl.children[i] ?? null);
      }
    }

    this.updateSelectionStyles();
  }

  private updateSelectionStyles(): void {
    for (const prevId of this.renderedSelectedIds) {
      if (!this.selectedIds.has(prevId)) {
        this.rowDoms.get(prevId)?.el.classList.remove("is-selected");
      }
    }
    for (const nextId of this.selectedIds) {
      const dom = this.rowDoms.get(nextId);
      if (dom) {
        dom.el.classList.add("is-selected");
      }
    }
    this.renderedSelectedIds = new Set(this.selectedIds);

    if (this.renderedFocusedId !== null && this.renderedFocusedId !== this.focusedId) {
      this.rowDoms.get(this.renderedFocusedId)?.el.classList.remove("is-focused");
    }
    if (this.focusedId !== null) {
      this.rowDoms.get(this.focusedId)?.el.classList.add("is-focused");
    }
    this.renderedFocusedId = this.focusedId;
  }
}

const appRoot = document.getElementById("app");
if (appRoot) {
  new LiveWatchApp(appRoot);
}
