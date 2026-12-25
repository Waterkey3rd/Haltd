import {
  categorizePeripheral,
  groupFreezePeripherals,
  type PeripheralCategory,
  quickFreezePresets,
} from "../../infoPanelCore";
import type { FreezePeripheralDto } from "../../shared/protocol";
import { type InfoKey, type InfoLocale, tInfo } from "./i18n";
import { ICONS } from "./icons";

export interface FreezePickerCallbacks {
  onChange: (nextSelected: string[]) => void;
}

function escapeHtml(text: string): string {
  return text
    .replace(/&/g, "&amp;")
    .replace(/</g, "&lt;")
    .replace(/>/g, "&gt;")
    .replace(/"/g, "&quot;");
}

function categoryLabel(locale: InfoLocale, category: PeripheralCategory): string {
  const key: InfoKey =
    category === "watchdog" ? "catWatchdog" : category === "timer" ? "catTimer" : "catComms";
  return tInfo(locale, key);
}

function formatRegAddr(addr: number, bit: number): string {
  return `0x${addr.toString(16).toUpperCase().padStart(8, "0")} [${bit}]`;
}

/**
 * Compact selected strip + VS Code symbol-table-style filterable peripheral popover.
 * Keeps 20-30 DBGMCU freeze bits out of the primary view until requested.
 */
export class FreezePicker {
  private open = false;
  private query = "";
  private activeIdx = 0;
  private popoverEl: HTMLDivElement | null = null;
  private stripRoot: HTMLElement | null = null;
  private locale: InfoLocale = "en";
  private available: FreezePeripheralDto[] = [];
  private selected = new Set<string>();
  private hasOverlay = false;
  private lastStripSig = "";
  private readonly onDocClick: (e: MouseEvent) => void;

  constructor(private readonly callbacks: FreezePickerCallbacks) {
    this.onDocClick = (e: MouseEvent) => {
      if (!this.open) return;
      const target = e.target as Node | null;
      if (this.popoverEl?.contains(target) || this.stripRoot?.contains(target)) {
        return;
      }
      this.close();
    };
    document.addEventListener("mousedown", this.onDocClick);
  }

  renderInto(
    container: HTMLElement,
    locale: InfoLocale,
    available: FreezePeripheralDto[],
    selectedList: string[],
    hasOverlay: boolean,
  ): void {
    const containerChanged = this.stripRoot !== container;
    this.stripRoot = container;
    this.locale = locale;
    this.available = available;
    this.selected = new Set(selectedList);
    this.hasOverlay = hasOverlay;

    if (containerChanged) this.lastStripSig = "";
    this.renderStrip();

    if (this.open) {
      this.refreshPopoverRows();
    }
  }

  private renderStrip(): void {
    const container = this.stripRoot;
    if (!container) return;
    const sortedSelected = Array.from(this.selected).sort((a, b) =>
      a.localeCompare(b, undefined, { numeric: true, sensitivity: "base" }),
    );
    const sig = `${this.locale}|${this.hasOverlay}|${sortedSelected.join(",")}`;
    if (sig === this.lastStripSig) return;
    this.lastStripSig = sig;

    container.replaceChildren();
    if (!this.hasOverlay) {
      const muted = document.createElement("span");
      muted.className = "hi-muted";
      muted.textContent = tInfo(this.locale, "freezeNoOverlay");
      container.append(muted);
      this.close();
      return;
    }

    const row = document.createElement("div");
    row.className = "hi-freeze-strip";

    if (sortedSelected.length === 0) {
      const empty = document.createElement("span");
      empty.className = "hi-muted";
      empty.textContent = tInfo(this.locale, "freezeEmpty");
      row.append(empty);
    } else {
      for (const name of sortedSelected) {
        const chip = document.createElement("span");
        chip.className = "hi-freeze-item";
        const label = document.createElement("span");
        label.className = "hi-mono";
        label.textContent = name;
        const rm = document.createElement("button");
        rm.type = "button";
        rm.className = "hi-inline-x";
        rm.title = name;
        rm.setAttribute("aria-label", `Remove ${name}`);
        rm.innerHTML = ICONS.close();
        rm.onclick = () => this.toggle(name);
        chip.append(label, rm);
        row.append(chip);
      }
    }

    const addBtn = document.createElement("button");
    addBtn.type = "button";
    addBtn.className = "hi-ghost-btn hi-freeze-trigger";
    addBtn.setAttribute("aria-expanded", String(this.open));
    addBtn.innerHTML = `${ICONS.plus()}<span>${escapeHtml(tInfo(this.locale, "freezeAdd"))}</span>`;
    addBtn.onclick = () => {
      if (this.open) {
        this.close();
      } else {
        this.openPopover(addBtn);
      }
    };
    row.append(addBtn);
    container.append(row);
  }

  private toggle(name: string): void {
    const next = new Set(this.selected);
    if (next.has(name)) {
      next.delete(name);
    } else {
      next.add(name);
    }
    this.selected = next;
    this.renderStrip();
    if (this.open) this.refreshPopoverRows();
    this.callbacks.onChange(Array.from(next));
  }

  private applyBulk(names: string[], mode: "add" | "replace"): void {
    const next = mode === "replace" ? new Set(names) : new Set([...this.selected, ...names]);
    this.selected = next;
    this.renderStrip();
    if (this.open) this.refreshPopoverRows();
    this.callbacks.onChange(Array.from(next));
  }

  private filteredItems(): FreezePeripheralDto[] {
    const q = this.query.trim().toLowerCase();
    if (!q) return this.available;
    return this.available.filter((p) => {
      const hex = p.addr.toString(16);
      const cat = categorizePeripheral(p.name);
      return p.name.toLowerCase().includes(q) || hex.includes(q) || cat.includes(q);
    });
  }

  private openPopover(anchor: HTMLElement): void {
    this.close();
    this.open = true;
    this.query = "";
    this.activeIdx = 0;

    const pop = document.createElement("div");
    pop.className = "hi-symbol-popover";
    pop.setAttribute("role", "dialog");
    pop.setAttribute("aria-label", tInfo(this.locale, "freezeTitle"));

    const searchRow = document.createElement("div");
    searchRow.className = "hi-symbol-search";
    searchRow.innerHTML = ICONS.search();

    const input = document.createElement("input");
    input.type = "text";
    input.className = "hi-symbol-input";
    input.placeholder = tInfo(this.locale, "freezeSearchPlaceholder");
    input.addEventListener("input", () => {
      this.query = input.value;
      this.activeIdx = 0;
      this.refreshPopoverRows();
    });
    input.addEventListener("keydown", (e) => this.handleKeydown(e));
    searchRow.append(input);

    const presets = quickFreezePresets(this.available);
    const presetBar = document.createElement("div");
    presetBar.className = "hi-symbol-presets";
    if (presets.watchdogs.length > 0) {
      const btn = document.createElement("button");
      btn.type = "button";
      btn.className = "hi-link-btn";
      btn.textContent = tInfo(this.locale, "freezePresetWatchdogs");
      btn.onclick = () => this.applyBulk(presets.watchdogs, "add");
      presetBar.append(btn);
    }
    if (presets.advancedTimers.length > 0) {
      const btn = document.createElement("button");
      btn.type = "button";
      btn.className = "hi-link-btn";
      btn.textContent = tInfo(this.locale, "freezePresetTimers");
      btn.onclick = () => this.applyBulk(presets.advancedTimers, "add");
      presetBar.append(btn);
    }
    const clearBtn = document.createElement("button");
    clearBtn.type = "button";
    clearBtn.className = "hi-link-btn";
    clearBtn.textContent = tInfo(this.locale, "freezePresetClear");
    clearBtn.onclick = () => this.applyBulk([], "replace");
    presetBar.append(clearBtn);

    const listEl = document.createElement("div");
    listEl.className = "hi-symbol-list";
    listEl.dataset.role = "list";

    pop.append(searchRow, presetBar, listEl);
    document.body.append(pop);
    this.popoverEl = pop;
    this.positionPopover(anchor, pop);
    this.refreshPopoverRows();
    input.focus();
  }

  private positionPopover(anchor: HTMLElement, pop: HTMLElement): void {
    const rect = anchor.getBoundingClientRect();
    const popWidth = Math.min(310, Math.max(200, window.innerWidth - 16));
    const popHeight = Math.min(280, window.innerHeight - 24);
    const left = Math.max(8, Math.min(rect.left, window.innerWidth - popWidth - 8));
    const spaceBelow = window.innerHeight - rect.bottom - 8;
    const top = spaceBelow >= 170 ? rect.bottom + 4 : Math.max(8, rect.top - popHeight - 4);
    pop.style.left = `${left}px`;
    pop.style.top = `${top}px`;
    pop.style.width = `${popWidth}px`;
    pop.style.maxHeight = `${popHeight}px`;
  }

  private refreshPopoverRows(): void {
    const listEl = this.popoverEl?.querySelector<HTMLElement>('[data-role="list"]');
    if (!listEl) return;
    listEl.replaceChildren();

    const groups = groupFreezePeripherals(this.filteredItems());
    let flatIdx = 0;

    for (const group of groups) {
      const heading = document.createElement("div");
      heading.className = "hi-symbol-group";
      heading.textContent = categoryLabel(this.locale, group.category);
      listEl.append(heading);

      for (const item of group.items) {
        const idx = flatIdx++;
        const checked = this.selected.has(item.name);
        const row = document.createElement("button");
        row.type = "button";
        row.className = `hi-symbol-row${checked ? " is-checked" : ""}${idx === this.activeIdx ? " is-active" : ""}`;
        row.dataset.name = item.name;
        row.innerHTML = `<span class="hi-check-box">${checked ? ICONS.check() : ""}</span><span class="hi-symbol-name hi-mono">${escapeHtml(item.name)}</span><span class="hi-symbol-meta hi-mono">${formatRegAddr(item.addr, item.bit)}</span>`;
        row.onclick = () => {
          this.activeIdx = idx;
          this.toggle(item.name);
        };
        listEl.append(row);
      }
    }

    if (flatIdx === 0) {
      const empty = document.createElement("div");
      empty.className = "hi-symbol-empty";
      empty.textContent = tInfo(this.locale, "treemapEmpty");
      listEl.append(empty);
    }
  }

  private handleKeydown(e: KeyboardEvent): void {
    const items = groupFreezePeripherals(this.filteredItems()).flatMap((g) => g.items);
    if (e.key === "Escape") {
      e.preventDefault();
      this.close();
    } else if (e.key === "ArrowDown" && items.length > 0) {
      e.preventDefault();
      this.activeIdx = (this.activeIdx + 1) % items.length;
      this.refreshPopoverRows();
    } else if (e.key === "ArrowUp" && items.length > 0) {
      e.preventDefault();
      this.activeIdx = (this.activeIdx - 1 + items.length) % items.length;
      this.refreshPopoverRows();
    } else if (e.key === "Enter" && items[this.activeIdx]) {
      e.preventDefault();
      this.toggle(items[this.activeIdx].name);
    }
  }

  close(): void {
    this.open = false;
    this.popoverEl?.remove();
    this.popoverEl = null;
  }

  dispose(): void {
    this.close();
    document.removeEventListener("mousedown", this.onDocClick);
  }
}
