import type { SymbolCompletionItem, WebviewToHostMessage } from "../../shared/liveWatchProtocol";

export interface AddInputDeps {
  readonly addInput: HTMLInputElement;
  readonly compPopup: HTMLElement;
  postMessage(message: WebviewToHostMessage): void;
  onBlurToTable(): void;
}

export class AddInputController {
  private compRequestId = 1;
  private completions: SymbolCompletionItem[] = [];
  private compActiveIndex = -1;
  private compTimer: number | undefined;

  constructor(private readonly deps: AddInputDeps) {
    this.wireEvents();
  }

  focus(selectAll = false): void {
    this.deps.addInput.focus();
    if (selectAll) {
      this.deps.addInput.select();
    }
  }

  applyCompletions(requestId: number, items: SymbolCompletionItem[]): void {
    if (requestId >= this.compRequestId - 1) {
      this.completions = items;
      this.compActiveIndex = items.length > 0 ? 0 : -1;
      this.renderCompletions();
    }
  }

  hide(): void {
    this.completions = [];
    this.compActiveIndex = -1;
    this.deps.compPopup.hidden = true;
  }

  private renderCompletions(): void {
    if (this.completions.length === 0) {
      this.hide();
      return;
    }
    const items = this.completions.map((item, idx) => {
      const row = document.createElement("div");
      row.className = "lw-comp-item" + (idx === this.compActiveIndex ? " is-active" : "");
      const name = document.createElement("span");
      name.className = "lw-comp-name";
      name.textContent = item.name;
      const meta = document.createElement("span");
      meta.className = "lw-comp-meta";
      meta.textContent = item.type ? `${item.type} · ${item.address}` : item.address;
      row.append(name, meta);
      row.addEventListener("mousedown", (e) => {
        e.preventDefault();
        this.deps.postMessage({ type: "add", expr: item.name });
        this.deps.addInput.value = "";
        this.hide();
      });
      return row;
    });
    this.deps.compPopup.replaceChildren(...items);
    this.deps.compPopup.hidden = false;

    const rect = this.deps.addInput.getBoundingClientRect();
    const spaceBelow = window.innerHeight - rect.bottom;
    this.deps.compPopup.style.left = `${Math.max(4, Math.min(rect.left, window.innerWidth - 300))}px`;
    if (spaceBelow >= 150) {
      this.deps.compPopup.style.top = `${rect.bottom + 2}px`;
      this.deps.compPopup.style.bottom = "";
    } else {
      this.deps.compPopup.style.top = "";
      this.deps.compPopup.style.bottom = `${window.innerHeight - rect.top + 2}px`;
    }
  }

  private wireEvents(): void {
    const { addInput, compPopup } = this.deps;

    addInput.addEventListener("input", () => {
      const q = addInput.value.trim();
      if (this.compTimer !== undefined) {
        window.clearTimeout(this.compTimer);
      }
      if (!q) {
        this.hide();
        return;
      }
      this.compTimer = window.setTimeout(() => {
        const requestId = this.compRequestId++;
        this.deps.postMessage({ type: "complete", requestId, query: q });
      }, 90);
    });

    addInput.addEventListener("keydown", (e) => {
      if (e.key === "ArrowDown" && !compPopup.hidden && this.completions.length > 0) {
        e.preventDefault();
        this.compActiveIndex = Math.min(this.completions.length - 1, this.compActiveIndex + 1);
        this.renderCompletions();
        return;
      }
      if (e.key === "ArrowUp" && !compPopup.hidden && this.completions.length > 0) {
        e.preventDefault();
        this.compActiveIndex = Math.max(0, this.compActiveIndex - 1);
        this.renderCompletions();
        return;
      }
      if (e.key === "Tab" && !compPopup.hidden && this.completions.length > 0) {
        e.preventDefault();
        const pick = this.completions[Math.max(0, this.compActiveIndex)];
        if (pick) {
          addInput.value = pick.name;
          this.hide();
        }
        return;
      }
      if (e.key === "Enter") {
        e.preventDefault();
        if (
          !compPopup.hidden &&
          this.compActiveIndex >= 0 &&
          this.completions[this.compActiveIndex]
        ) {
          addInput.value = this.completions[this.compActiveIndex].name;
          this.hide();
          return;
        }
        const expr = addInput.value.trim();
        if (expr) {
          this.deps.postMessage({ type: "add", expr });
          addInput.value = "";
          this.hide();
        }
        return;
      }
      if (e.key === "Escape") {
        e.preventDefault();
        if (!compPopup.hidden) {
          this.hide();
        } else {
          addInput.blur();
          this.deps.onBlurToTable();
        }
      }
    });

    addInput.addEventListener("blur", () => {
      window.setTimeout(() => this.hide(), 150);
    });
  }
}
