import { hierarchy, treemap, treemapSquarify } from "d3-hierarchy";
import {
  buildTreemapTree,
  computeFileDeltas,
  formatBytes,
  formatDeltaBytes,
  normalizeSourceFile,
  regionDelta,
  type TreemapTreeNode,
} from "../../infoPanelCore";
import type { InfoSnapshot } from "../../shared/infoProtocol";
import type { MemoryMapSymbol } from "../../shared/protocol";
import { type InfoLocale, tInfo } from "./i18n";
import { ICONS } from "./icons";

export interface MemoryMapCallbacks {
  onJumpToSource: (file: string, line: number | null) => void;
  onAddToLiveWatch: (expr: string) => void;
}

type TableTab = "symbols" | "delta" | "sections";
type MemKindFilter = "all" | "flash" | "ram";

const REGION_PALETTE = [
  "var(--hi-region-flash)",
  "var(--hi-region-ram)",
  "var(--hi-region-tcm)",
  "var(--hi-region-alt)",
];

function regionColor(name: string, kind: string): string {
  const lower = name.toLowerCase();
  if (lower.includes("tcm") || lower.includes("ccm")) return REGION_PALETTE[2];
  if (kind === "flash") return REGION_PALETTE[0];
  if (kind === "ram") return REGION_PALETTE[1];
  return REGION_PALETTE[3];
}

function escapeHtml(text: string): string {
  return text
    .replace(/&/g, "&amp;")
    .replace(/</g, "&lt;")
    .replace(/>/g, "&gt;")
    .replace(/"/g, "&quot;");
}

function findSubtree(root: TreemapTreeNode, path: string[]): TreemapTreeNode {
  let node = root;
  for (const seg of path) {
    const child = node.children?.find((c) => c.name === seg);
    if (!child) break;
    node = child;
  }
  return node;
}

export class MemoryMapView {
  private regionFilter: string | null = null;
  private kindFilter: MemKindFilter = "all";
  private tableTab: TableTab = "symbols";
  private showDelta = true;
  private query = "";
  private drillPath: string[] = [];
  private snapshot: InfoSnapshot | null = null;
  private rootEl: HTMLElement | null = null;
  private bodyEl: HTMLDivElement | null = null;
  private regionBtns = new Map<string, HTMLButtonElement>();
  private kindBtns = new Map<MemKindFilter, HTMLButtonElement>();
  private lastDataSig = "";

  constructor(private readonly callbacks: MemoryMapCallbacks) {}

  selectRegion(regionName: string | null): void {
    this.regionFilter = regionName;
    this.drillPath = [];
    this.syncFilterButtons();
    if (this.bodyEl && this.snapshot) {
      this.renderBody(this.bodyEl, this.snapshot, this.locale);
    }
  }

  private locale: InfoLocale = "en";

  private syncFilterButtons(): void {
    for (const [name, btn] of this.regionBtns) {
      btn.classList.toggle("is-selected", this.regionFilter === name);
    }
    for (const [mode, btn] of this.kindBtns) {
      btn.classList.toggle("is-active", this.kindFilter === mode);
    }
  }

  render(container: HTMLElement, snapshot: InfoSnapshot, locale: InfoLocale): void {
    const map = snapshot.memoryMap;
    const dataSig = `${locale}|${snapshot.loadingMap}|${snapshot.workspaceRoot ?? ""}|${this.showDelta}|${
      map
        ? `${map.flashBytes}:${map.ramBytes}:${map.regions.length}:${map.symbols.length}:${map.sections.length}`
        : "none"
    }|${snapshot.previousBuild?.elfMtimeMs ?? ""}`;
    if (this.rootEl === container && dataSig === this.lastDataSig && container.firstElementChild) {
      this.snapshot = snapshot;
      this.locale = locale;
      return;
    }
    this.lastDataSig = dataSig;
    this.rootEl = container;
    this.snapshot = snapshot;
    this.locale = locale;
    this.regionBtns.clear();
    this.kindBtns.clear();
    this.bodyEl = null;
    container.replaceChildren();

    if (!map) {
      const empty = document.createElement("div");
      empty.className = "hi-empty-state";
      empty.textContent = snapshot.loadingMap
        ? tInfo(locale, "memoryLoading")
        : tInfo(locale, "memoryUnavailable");
      container.append(empty);
      return;
    }

    // 1. Region bar filter strip
    const regionStrip = document.createElement("div");
    regionStrip.className = "hi-mm-regions";
    for (const region of map.regions) {
      if (region.usedBytes === 0 && region.size === 0) continue;
      const pct = region.size > 0 ? Math.min(100, (region.usedBytes / region.size) * 100) : 0;
      const delta = this.showDelta
        ? regionDelta(region.name, region.usedBytes, snapshot.previousBuild)
        : null;
      const active = this.regionFilter === region.name;

      const btn = document.createElement("button");
      btn.type = "button";
      btn.className = `hi-mm-region-bar${active ? " is-selected" : ""}`;
      btn.onclick = () => {
        this.regionFilter = this.regionFilter === region.name ? null : region.name;
        this.drillPath = [];
        this.syncFilterButtons();
        if (this.bodyEl && this.snapshot) {
          this.renderBody(this.bodyEl, this.snapshot, this.locale);
        }
      };

      const capText = region.size > 0 ? `/ ${formatBytes(region.size)}` : "";
      const pctText = region.size > 0 ? `${pct.toFixed(1)}%` : "";
      const deltaText = formatDeltaBytes(delta);
      const deltaCls = delta && delta > 0 ? "is-pos" : delta && delta < 0 ? "is-neg" : "";

      btn.innerHTML = `
        <div class="hi-bar-head">
          <span class="hi-bar-name hi-mono">${escapeHtml(region.name)}</span>
          <span class="hi-bar-vals hi-mono">
            ${escapeHtml(formatBytes(region.usedBytes))} ${escapeHtml(capText)}
            ${pctText ? `<span class="hi-muted">${pctText}</span>` : ""}
            ${deltaText ? `<span class="hi-delta ${deltaCls}">${escapeHtml(deltaText)}</span>` : ""}
          </span>
        </div>
        <div class="hi-bar-track">
          <div class="hi-bar-fill" style="width:${pct.toFixed(2)}%;background:${regionColor(region.name, region.kind)}"></div>
        </div>
      `;
      this.regionBtns.set(region.name, btn);
      regionStrip.append(btn);
    }

    // 2. Controls row (Flash/RAM segment + Build delta toggle + symbol filter)
    const controls = document.createElement("div");
    controls.className = "hi-mm-controls";

    const seg = document.createElement("div");
    seg.className = "hi-segmented";
    for (const mode of ["all", "flash", "ram"] as const) {
      const b = document.createElement("button");
      b.type = "button";
      b.className = `hi-seg-btn${this.kindFilter === mode ? " is-active" : ""}`;
      b.textContent = tInfo(
        locale,
        mode === "all" ? "filterAll" : mode === "flash" ? "filterFlash" : "filterRam",
      );
      b.onclick = () => {
        if (this.kindFilter === mode) return;
        this.kindFilter = mode;
        this.drillPath = [];
        this.syncFilterButtons();
        if (this.bodyEl && this.snapshot) {
          this.renderBody(this.bodyEl, this.snapshot, this.locale);
        }
      };
      this.kindBtns.set(mode, b);
      seg.append(b);
    }

    const deltaToggle = document.createElement("label");
    deltaToggle.className = "hi-check-label";
    const deltaInput = document.createElement("input");
    deltaInput.type = "checkbox";
    deltaInput.checked = this.showDelta;
    deltaInput.onchange = () => {
      this.showDelta = deltaInput.checked;
      this.lastDataSig = "";
      this.render(container, this.snapshot ?? snapshot, this.locale);
    };
    const deltaSpan = document.createElement("span");
    deltaSpan.textContent = tInfo(locale, "showDelta");
    deltaToggle.append(deltaInput, deltaSpan);

    const searchWrap = document.createElement("div");
    searchWrap.className = "hi-mm-search";
    searchWrap.innerHTML = ICONS.search();
    const searchInput = document.createElement("input");
    searchInput.type = "text";
    searchInput.value = this.query;
    searchInput.placeholder = tInfo(locale, "symbolFilterPlaceholder");
    searchInput.oninput = () => {
      this.query = searchInput.value;
      if (this.bodyEl && this.snapshot) {
        this.renderBody(this.bodyEl, this.snapshot, this.locale);
      }
    };
    searchWrap.append(searchInput);

    controls.append(seg, deltaToggle, searchWrap);

    const bodyEl = document.createElement("div");
    bodyEl.className = "hi-mm-body";
    this.bodyEl = bodyEl;
    container.append(regionStrip, controls, bodyEl);
    this.renderBody(bodyEl, snapshot, locale);
  }

  private filteredSymbols(snapshot: InfoSnapshot): MemoryMapSymbol[] {
    const map = snapshot.memoryMap;
    if (!map) return [];
    const q = this.query.trim().toLowerCase();
    return map.symbols.filter((sym) => {
      if (this.regionFilter && sym.region !== this.regionFilter) return false;
      if (this.kindFilter !== "all" && sym.memoryKind !== this.kindFilter) return false;
      if (q) {
        const rel = normalizeSourceFile(sym.file, snapshot.workspaceRoot).toLowerCase();
        if (!sym.name.toLowerCase().includes(q) && !rel.includes(q)) return false;
      }
      return true;
    });
  }

  private renderBody(bodyEl: HTMLElement, snapshot: InfoSnapshot, locale: InfoLocale): void {
    bodyEl.replaceChildren();
    const symbols = this.filteredSymbols(snapshot);

    // Left: Treemap + breadcrumbs
    const left = document.createElement("div");
    left.className = "hi-mm-treemap-pane";

    const crumbs = document.createElement("div");
    crumbs.className = "hi-breadcrumbs";
    const rootBtn = document.createElement("button");
    rootBtn.type = "button";
    rootBtn.className = "hi-crumb";
    rootBtn.textContent = tInfo(locale, "treemapAll");
    rootBtn.onclick = () => {
      this.drillPath = [];
      this.renderBody(bodyEl, snapshot, locale);
    };
    crumbs.append(rootBtn);

    this.drillPath.forEach((seg, idx) => {
      const sep = document.createElement("span");
      sep.className = "hi-crumb-sep";
      sep.textContent = "/";
      const btn = document.createElement("button");
      btn.type = "button";
      btn.className = "hi-crumb";
      btn.textContent = seg;
      btn.onclick = () => {
        this.drillPath = this.drillPath.slice(0, idx + 1);
        this.renderBody(bodyEl, snapshot, locale);
      };
      crumbs.append(sep, btn);
    });

    const stage = document.createElement("div");
    stage.className = "hi-treemap-stage";
    left.append(crumbs, stage);

    // Right: Tabbed table (Top symbols / Delta / Sections)
    const right = document.createElement("div");
    right.className = "hi-mm-table-pane";
    const tabs = document.createElement("div");
    tabs.className = "hi-subtabs";
    for (const tab of ["symbols", "delta", "sections"] as const) {
      const b = document.createElement("button");
      b.type = "button";
      b.className = `hi-subtab${this.tableTab === tab ? " is-active" : ""}`;
      b.textContent = tInfo(
        locale,
        tab === "symbols"
          ? "viewTopSymbols"
          : tab === "delta"
            ? "viewLargestDelta"
            : "viewSections",
      );
      b.onclick = () => {
        this.tableTab = tab;
        this.renderBody(bodyEl, snapshot, locale);
      };
      tabs.append(b);
    }

    const tableWrap = document.createElement("div");
    tableWrap.className = "hi-mm-table-wrap";
    right.append(tabs, tableWrap);
    bodyEl.append(left, right);

    this.renderTreemap(stage, symbols, snapshot, locale, () =>
      this.renderBody(bodyEl, snapshot, locale),
    );
    this.renderTable(tableWrap, symbols, snapshot, locale);
  }

  private renderTreemap(
    stage: HTMLElement,
    symbols: MemoryMapSymbol[],
    snapshot: InfoSnapshot,
    locale: InfoLocale,
    rerender: () => void,
  ): void {
    if (symbols.length === 0) {
      stage.innerHTML = `<div class="hi-empty-inline">${escapeHtml(tInfo(locale, "treemapEmpty"))}</div>`;
      return;
    }
    const fullTree = buildTreemapTree(symbols, snapshot.workspaceRoot);
    const activeSubtree = findSubtree(fullTree, this.drillPath);
    const width = Math.max(180, stage.clientWidth || 280);
    const height = Math.max(170, stage.clientHeight || 210);

    const root = hierarchy<TreemapTreeNode>(activeSubtree)
      .sum((d) => d.size ?? 0)
      .sort((a, b) => (b.value ?? 0) - (a.value ?? 0));

    const layout = treemap<TreemapTreeNode>()
      .tile(treemapSquarify)
      .size([width, height])
      .paddingInner(2)
      .round(true)(root);

    const children = layout.children ?? [];
    const total = layout.value || 1;

    for (const node of children) {
      const w = Math.max(0, node.x1 - node.x0);
      const h = Math.max(0, node.y1 - node.y0);
      if (w < 3 || h < 3) continue;

      const tile = document.createElement("button");
      tile.type = "button";
      tile.className = "hi-tile";
      const val = node.value ?? 0;
      const pct = ((val / total) * 100).toFixed(1);
      const isLeaf = Boolean(node.data.symbol);
      const memKind = node.data.symbol?.memoryKind ?? (this.kindFilter === "ram" ? "ram" : "flash");

      tile.style.left = `${(node.x0 / width) * 100}%`;
      tile.style.top = `${(node.y0 / height) * 100}%`;
      tile.style.width = `${(w / width) * 100}%`;
      tile.style.height = `${(h / height) * 100}%`;
      tile.style.setProperty("--tile-accent", regionColor(node.data.symbol?.region ?? "", memKind));
      tile.title = `${node.data.name}\n${formatBytes(val)} (${pct}%)`;

      if (w >= 46 && h >= 22) {
        const nameEl = document.createElement("span");
        nameEl.className = "hi-tile-name hi-mono";
        nameEl.textContent = node.data.name;
        tile.append(nameEl);
        if (h >= 36 && w >= 60) {
          const sizeEl = document.createElement("span");
          sizeEl.className = "hi-tile-size hi-mono";
          sizeEl.textContent = `${formatBytes(val)} (${pct}%)`;
          tile.append(sizeEl);
        }
      }

      tile.onclick = () => {
        if (isLeaf && node.data.symbol?.file) {
          this.callbacks.onJumpToSource(node.data.symbol.file, node.data.symbol.line);
        } else if (!isLeaf && node.data.children && node.data.children.length > 0) {
          this.drillPath = [...this.drillPath, node.data.name];
          rerender();
        }
      };
      stage.append(tile);
    }
  }

  private renderTable(
    wrap: HTMLElement,
    symbols: MemoryMapSymbol[],
    snapshot: InfoSnapshot,
    locale: InfoLocale,
  ): void {
    const table = document.createElement("table");
    table.className = "hi-table";

    if (this.tableTab === "symbols") {
      table.innerHTML = `<thead><tr><th>${escapeHtml(tInfo(locale, "colSymbol"))}</th><th>${escapeHtml(tInfo(locale, "colRegion"))}</th><th class="hi-num">${escapeHtml(tInfo(locale, "colSize"))}</th><th></th></tr></thead>`;
      const tbody = table.createTBody();
      for (const sym of symbols.slice(0, 120)) {
        const tr = tbody.insertRow();
        const nameTd = tr.insertCell();
        const rel = normalizeSourceFile(sym.file, snapshot.workspaceRoot);
        nameTd.innerHTML = `<div class="hi-sym-cell"><span class="hi-mono">${escapeHtml(sym.name)}</span><span class="hi-sym-file hi-muted">${escapeHtml(rel)}${sym.line ? `:${sym.line}` : ""}</span></div>`;
        if (sym.file) {
          nameTd.className = "hi-clickable";
          nameTd.title = tInfo(locale, "jumpSource");
          nameTd.onclick = () => this.callbacks.onJumpToSource(sym.file!, sym.line);
        }
        const regTd = tr.insertCell();
        regTd.className = "hi-mono hi-muted";
        regTd.textContent = sym.region;
        const sizeTd = tr.insertCell();
        sizeTd.className = "hi-num hi-mono";
        sizeTd.textContent = formatBytes(sym.size);

        const actTd = tr.insertCell();
        actTd.className = "hi-row-actions";
        if (sym.kind === "object") {
          const watchBtn = document.createElement("button");
          watchBtn.type = "button";
          watchBtn.className = "hi-icon-btn";
          watchBtn.title = tInfo(locale, "addWatch");
          watchBtn.setAttribute("aria-label", tInfo(locale, "addWatch"));
          watchBtn.innerHTML = ICONS.eye();
          watchBtn.onclick = () => this.callbacks.onAddToLiveWatch(sym.name);
          actTd.append(watchBtn);
        }
      }
    } else if (this.tableTab === "delta") {
      const deltas = computeFileDeltas(
        snapshot.memoryMap?.symbols ?? [],
        snapshot.previousBuild,
        snapshot.workspaceRoot,
        this.kindFilter,
      );
      table.innerHTML = `<thead><tr><th>${escapeHtml(tInfo(locale, "colFile"))}</th><th class="hi-num">${escapeHtml(tInfo(locale, "colSize"))}</th><th class="hi-num">${escapeHtml(tInfo(locale, "colDelta"))}</th></tr></thead>`;
      const tbody = table.createTBody();
      for (const item of deltas.slice(0, 80)) {
        const tr = tbody.insertRow();
        const fTd = tr.insertCell();
        fTd.className = "hi-mono";
        fTd.textContent = item.file;
        const sTd = tr.insertCell();
        sTd.className = "hi-num hi-mono";
        sTd.textContent = formatBytes(item.size);
        const dTd = tr.insertCell();
        dTd.className = `hi-num hi-mono ${item.delta > 0 ? "is-pos" : item.delta < 0 ? "is-neg" : "hi-muted"}`;
        dTd.textContent = item.delta === 0 ? "0" : formatDeltaBytes(item.delta);
      }
    } else {
      const secs = (snapshot.memoryMap?.sections ?? []).filter((s) => {
        if (this.regionFilter && s.region !== this.regionFilter) return false;
        if (this.kindFilter !== "all" && s.kind !== this.kindFilter) return false;
        return true;
      });
      table.innerHTML = `<thead><tr><th>${escapeHtml(tInfo(locale, "colSection"))}</th><th class="hi-num">${escapeHtml(tInfo(locale, "colVma"))}</th><th class="hi-num">${escapeHtml(tInfo(locale, "colLma"))}</th><th class="hi-num">${escapeHtml(tInfo(locale, "colSize"))}</th></tr></thead>`;
      const tbody = table.createTBody();
      for (const sec of secs) {
        const tr = tbody.insertRow();
        const nTd = tr.insertCell();
        nTd.className = "hi-mono";
        nTd.textContent = sec.name;
        const vTd = tr.insertCell();
        vTd.className = "hi-num hi-mono hi-muted";
        vTd.textContent = sec.address;
        const lTd = tr.insertCell();
        lTd.className = "hi-num hi-mono hi-muted";
        lTd.textContent = sec.lma && sec.lma !== sec.address ? sec.lma : "—";
        const sTd = tr.insertCell();
        sTd.className = "hi-num hi-mono";
        sTd.textContent = formatBytes(sec.size);
      }
    }

    wrap.append(table);
  }
}
