import { getLocale } from "../i18n";
import { type DerivedTableView, nearestTableRowIndex } from "./derivedView";

const ROW_HEIGHT = 24;
const PAGE = 32;

export function tableWindow(count: number, scrollTop: number) {
  const start = Math.max(0, Math.min(Math.floor(scrollTop / ROW_HEIGHT) - 6, count - PAGE));
  const end = Math.min(count, start + PAGE);
  return { start, end, above: start * ROW_HEIGHT, below: (count - end) * ROW_HEIGHT };
}

export class DerivedTable {
  readonly element = document.createElement("details");
  private readonly title = document.createElement("summary");
  private readonly wrap = document.createElement("div");
  private readonly table = document.createElement("table");
  private readonly body = document.createElement("tbody");
  private model?: DerivedTableView;
  private original?: DerivedTableView;
  private readonly filter = document.createElement("input");
  private range = [-Infinity, Infinity];
  private cursor: number | null = null;
  private selected = -1;
  private start = -1;
  private scrollTop = 0;
  private scrollLeft = 0;

  constructor(private readonly jump: (t: number) => void) {
    this.element.open = true;
    this.element.className = "derived-table-section";
    this.wrap.className = "derived-table-wrap";
    this.table.className = "derived-table";
    this.table.append(this.body);
    this.wrap.append(this.table);
    const label = document.createElement("label");
    this.filter.type = "checkbox";
    label.append(this.filter, getLocale() === "zh-CN" ? "仅当前视口" : "Visible range only");
    this.filter.onchange = () => {
      this.scrollTop = 0;
      this.updateRange(this.range[0], this.range[1], true);
    };
    this.element.append(this.title, label, this.wrap);
    this.wrap.onscroll = () => {
      if (!this.wrap.clientHeight) return;
      this.scrollTop = this.wrap.scrollTop;
      this.scrollLeft = this.wrap.scrollLeft;
      this.paint();
    };
    this.element.ontoggle = () => this.restoreScroll();
  }

  restoreScroll() {
    if (!this.element.open) return;
    this.wrap.scrollTop = this.scrollTop;
    this.wrap.scrollLeft = this.scrollLeft;
  }

  update(model: DerivedTableView, cursor: number | null, start: number, end: number) {
    const changed = this.original !== model;
    this.original = model;
    if (changed || this.cursor !== cursor || this.range[0] !== start || this.range[1] !== end) {
      this.updateRange(start, end, true, cursor);
    }
  }

  updateRange(start: number, end: number, force = false, cursor = this.cursor) {
    const source = this.original;
    this.range = [start, end];
    if (!source || (!force && !this.filter.checked)) return;
    const model = this.filter.checked
      ? { ...source, rows: source.rows.filter((row) => row.tSec >= start && row.tSec <= end) }
      : source;
    if (model !== this.model) {
      this.title.textContent = `${model.name} (${model.rows.length})`;
      this.table.deleteTHead();
      const header = this.table.createTHead().insertRow();
      for (const col of ["t (s)", ...model.columns]) {
        const th = document.createElement("th");
        th.textContent = col;
        header.append(th);
      }
      this.model = model;
      this.start = -1;
    }
    const nearest = nearestTableRowIndex(model.rows, cursor);
    if (nearest !== this.selected) {
      this.start = -1;
      this.selected = nearest;
    }
    if (this.cursor !== cursor && nearest >= 0) {
      this.scrollTop = Math.max(0, (nearest - 3) * ROW_HEIGHT);
    }
    this.cursor = cursor;
    this.scrollTop = Math.min(this.scrollTop, Math.max(0, model.rows.length - 1) * ROW_HEIGHT);
    this.paint();
    this.restoreScroll();
  }

  private paint() {
    if (!this.model) return;
    const { rows, columns } = this.model;
    const { start, end, above, below } = tableWindow(rows.length, this.scrollTop);
    if (start === this.start) return;
    this.start = start;
    const frag = document.createDocumentFragment();
    const spacer = (height: number) => {
      if (!height) return;
      const tr = document.createElement("tr");
      tr.setAttribute("aria-hidden", "true");
      const td = tr.insertCell();
      td.colSpan = columns.length + 1;
      td.style.cssText = `height:${height}px;padding:0;border:0`;
      frag.append(tr);
    };
    spacer(above);
    for (let i = start; i < end; i++) {
      const row = rows[i];
      const tr = document.createElement("tr");
      tr.style.height = `${ROW_HEIGHT}px`;
      tr.classList.toggle("is-cursor-row", i === this.selected);
      tr.title =
        getLocale() === "zh-CN" ? "点击跳转主时间轴光标至此" : "Click to jump Timeline cursor here";
      tr.onclick = () => this.jump(row.tSec);
      const time = tr.insertCell();
      time.className = "mono";
      time.textContent = row.tSec.toFixed(6);
      for (const col of columns) tr.insertCell().textContent = String(row.cells[col] ?? "—");
      frag.append(tr);
    }
    spacer(below);
    this.body.replaceChildren(frag);
  }
}
