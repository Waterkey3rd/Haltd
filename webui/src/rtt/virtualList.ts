import { AnsiUp } from "ansi_up";
import { formatHostTs, type LogLine } from "./lineRing";

const ROW_HEIGHT = 20;
const OVERSCAN = 16;

export interface VirtualListOptions {
  viewport: HTMLElement;
  onUserScrollChange?: (pinnedAtBottom: boolean) => void;
}

/**
 * Fixed-height virtualized log viewport with rAF batching and real ANSI SGR rendering.
 * Keeps DOM node count O(visible rows) even with 50,000+ buffered lines.
 */
export class VirtualLogList {
  private readonly spacer = document.createElement("div");
  private readonly layer = document.createElement("div");
  private readonly ansi = new AnsiUp();

  private items: LogLine[] = [];
  private showTimestamps = false;
  private highlightIndex = -1;
  private paused = false;
  private pinnedAtBottom = true;
  private rafPending = false;
  private renderedRange: [number, number] = [-1, -1];
  private dirty = true;

  constructor(private readonly opts: VirtualListOptions) {
    this.ansi.escape_html = true;
    this.ansi.use_classes = false;

    this.spacer.className = "rtt-vlog-spacer";
    this.layer.className = "rtt-vlog-layer";
    this.spacer.append(this.layer);
    opts.viewport.replaceChildren(this.spacer);

    opts.viewport.addEventListener("scroll", () => {
      const vp = opts.viewport;
      const atBottom = vp.scrollTop + vp.clientHeight >= vp.scrollHeight - ROW_HEIGHT * 1.5;
      if (atBottom !== this.pinnedAtBottom) {
        this.pinnedAtBottom = atBottom;
        opts.onUserScrollChange?.(atBottom);
      }
      this.scheduleRender();
    });

    new ResizeObserver(() => this.scheduleRender()).observe(opts.viewport);
  }

  setPaused(paused: boolean): void {
    this.paused = paused;
    if (!paused) {
      this.pinnedAtBottom = true;
      this.scrollToBottom();
    }
  }

  setShowTimestamps(show: boolean): void {
    if (this.showTimestamps === show) return;
    this.showTimestamps = show;
    this.dirty = true;
    this.scheduleRender();
  }

  setHighlightIndex(index: number): void {
    this.highlightIndex = index;
    this.dirty = true;
    if (index >= 0 && index < this.items.length) {
      const targetTop = index * ROW_HEIGHT;
      const vp = this.opts.viewport;
      vp.scrollTop = Math.max(0, targetTop - vp.clientHeight * 0.4);
    }
    this.scheduleRender();
  }

  setItems(items: LogLine[], forceScrollBottom = false): void {
    this.items = items;
    this.dirty = true;
    this.spacer.style.height = `${Math.max(items.length * ROW_HEIGHT, this.opts.viewport.clientHeight)}px`;
    if (forceScrollBottom || (!this.paused && this.pinnedAtBottom)) {
      this.scrollToBottom();
    }
    this.scheduleRender();
  }

  scrollToBottom(): void {
    const vp = this.opts.viewport;
    vp.scrollTop = Math.max(0, this.items.length * ROW_HEIGHT - vp.clientHeight);
  }

  private scheduleRender(): void {
    if (this.rafPending) return;
    this.rafPending = true;
    requestAnimationFrame(() => {
      this.rafPending = false;
      this.renderNow();
    });
  }

  private renderNow(): void {
    const vp = this.opts.viewport;
    const total = this.items.length;
    const height = vp.clientHeight || 400;
    const start = Math.max(0, Math.floor(vp.scrollTop / ROW_HEIGHT) - OVERSCAN);
    const end = Math.min(total, Math.ceil((vp.scrollTop + height) / ROW_HEIGHT) + OVERSCAN);

    if (!this.dirty && start === this.renderedRange[0] && end === this.renderedRange[1]) {
      return;
    }
    this.dirty = false;
    this.renderedRange = [start, end];

    const frag = document.createDocumentFragment();
    this.layer.style.transform = `translateY(${start * ROW_HEIGHT}px)`;

    for (let i = start; i < end; i++) {
      const line = this.items[i];
      const row = document.createElement("div");
      row.className = `rtt-log-row lvl-${line.level}${i === this.highlightIndex ? " is-match" : ""}`;
      row.style.height = `${ROW_HEIGHT}px`;

      if (this.showTimestamps) {
        const ts = document.createElement("span");
        ts.className = "rtt-log-ts";
        ts.textContent = formatHostTs(line.tsMs);
        row.append(ts);
      }

      const content = document.createElement("span");
      content.className = "rtt-log-text";
      content.innerHTML = this.ansi.ansi_to_html(line.raw) || "&nbsp;";
      row.append(content);
      frag.append(row);
    }

    this.layer.replaceChildren(frag);
  }
}
