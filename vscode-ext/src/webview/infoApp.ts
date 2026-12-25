import "./infoApp.css";
import type {
  InfoHostMessage,
  InfoSnapshot,
  InfoToast,
  InfoWebviewMessage,
} from "../shared/infoProtocol";
import { FreezePicker } from "./info/freezePicker";
import { type InfoLocale, resolveLocale, tInfo } from "./info/i18n";
import { ICONS } from "./info/icons";
import { MemoryMapView } from "./info/memoryMapView";
import { escapeHtml, fillSessionDetails, makeIconButton, OverviewView } from "./info/overviewView";

interface VsCodeApi {
  postMessage(message: InfoWebviewMessage): void;
}

declare function acquireVsCodeApi(): VsCodeApi;

const vscodeApi = acquireVsCodeApi();
const post = (msg: InfoWebviewMessage): void => vscodeApi.postMessage(msg);

class InfoApp {
  private snapshot: InfoSnapshot | null = null;
  private activeView: "overview" | "memmap" = "overview";
  private shellLocale: InfoLocale | null = null;
  private sessionPopoverOpen = false;
  private toastTimer: number | undefined;

  private readonly root = document.getElementById("app") as HTMLElement;
  private readonly freezePicker: FreezePicker;
  private readonly overviewView: OverviewView;
  private readonly memoryMapView: MemoryMapView;

  private navTabs = new Map<"overview" | "memmap", HTMLButtonElement>();
  private toastEl: HTMLElement | null = null;
  private pulseBtn: HTMLButtonElement | null = null;
  private pulsePopover: HTMLDivElement | null = null;
  private emptyEl: HTMLDivElement | null = null;
  private overviewEl: HTMLDivElement | null = null;
  private memmapEl: HTMLDivElement | null = null;

  constructor() {
    this.freezePicker = new FreezePicker({
      onChange: (peripherals) => post({ type: "setFreezeOnHalt", peripherals }),
    });
    this.memoryMapView = new MemoryMapView({
      onJumpToSource: (file, line) => post({ type: "jumpToSource", file, line }),
      onAddToLiveWatch: (expr) => post({ type: "addToLiveWatch", expr }),
    });
    this.overviewView = new OverviewView({
      post,
      freezePicker: this.freezePicker,
      onSelectRegion: (regionName) => {
        this.activeView = "memmap";
        this.syncViewVisibility();
        this.memoryMapView.selectRegion(regionName);
        if (this.snapshot && this.memmapEl) {
          this.memoryMapView.render(this.memmapEl, this.snapshot, this.locale);
        }
      },
    });

    window.addEventListener("message", (event: MessageEvent<InfoHostMessage>) => {
      const msg = event.data;
      if (!msg || typeof msg !== "object") return;
      if (msg.type === "snapshot") {
        this.snapshot = msg.data;
        this.syncSnapshot();
      } else if (msg.type === "session" && this.snapshot) {
        this.snapshot = { ...this.snapshot, session: msg.data };
        this.updateSessionPulse();
        this.overviewView.updateSession(msg.data, this.locale);
      } else if (msg.type === "toast") {
        this.showToast(msg.data);
      } else if (msg.type === "view") {
        if (this.activeView !== msg.view) {
          this.activeView = msg.view;
          this.freezePicker.close();
          this.syncSnapshot();
        }
      }
    });

    document.addEventListener("mousedown", (e) => {
      if (!this.sessionPopoverOpen) return;
      const target = e.target as Node | null;
      if (this.pulsePopover?.contains(target) || this.pulseBtn?.contains(target)) return;
      this.closeSessionPopover();
    });

    post({ type: "ready" });
  }

  private get locale(): InfoLocale {
    return resolveLocale(this.snapshot?.locale);
  }

  private ensureShell(locale: InfoLocale): void {
    if (this.shellLocale === locale && this.root.firstElementChild) return;
    this.shellLocale = locale;
    this.navTabs.clear();
    this.root.replaceChildren();
    this.closeSessionPopover();

    const header = document.createElement("header");
    header.className = "hi-header";

    const nav = document.createElement("nav");
    nav.className = "hi-nav";
    for (const view of ["overview", "memmap"] as const) {
      const btn = document.createElement("button");
      btn.type = "button";
      btn.className = "hi-nav-tab";
      btn.textContent = tInfo(locale, view === "overview" ? "tabOverview" : "tabMemoryMap");
      btn.onclick = () => {
        if (this.activeView === view) return;
        this.activeView = view;
        this.freezePicker.close();
        this.syncSnapshot();
      };
      this.navTabs.set(view, btn);
      nav.append(btn);
    }

    const pulseBtn = document.createElement("button");
    pulseBtn.type = "button";
    pulseBtn.className = "hi-pulse-btn";
    pulseBtn.onclick = () => this.toggleSessionPopover();
    this.pulseBtn = pulseBtn;

    const toastEl = document.createElement("div");
    toastEl.className = "hi-toast";
    toastEl.hidden = true;
    this.toastEl = toastEl;

    const actions = document.createElement("div");
    actions.className = "hi-header-actions";
    actions.append(
      makeIconButton(ICONS.refresh(), tInfo(locale, "refreshAll"), () =>
        post({ type: "refreshAll" }),
      ),
      makeIconButton(ICONS.sliders(), tInfo(locale, "configureWizard"), () =>
        post({ type: "openConfigureWizard" }),
      ),
      makeIconButton(ICONS.fileCode(), tInfo(locale, "openProjectYaml"), () =>
        post({ type: "openYaml", which: "project" }),
      ),
    );

    header.append(nav, pulseBtn, toastEl, actions);

    const main = document.createElement("main");
    main.className = "hi-main";

    this.emptyEl = document.createElement("div");
    this.emptyEl.className = "hi-empty-state";
    this.emptyEl.textContent = tInfo(locale, "noWorkspace");
    this.emptyEl.hidden = true;

    this.overviewEl = document.createElement("div");
    this.overviewEl.className = "hi-view-pane";

    this.memmapEl = document.createElement("div");
    this.memmapEl.className = "hi-view-pane hi-view-memmap";
    this.memmapEl.hidden = true;

    main.append(this.emptyEl, this.overviewEl, this.memmapEl);
    this.root.append(header, main);
  }

  private syncViewVisibility(): void {
    const hasWorkspace = Boolean(this.snapshot?.workspaceRoot);
    for (const [view, btn] of this.navTabs) {
      btn.classList.toggle("is-active", this.activeView === view);
    }
    if (this.emptyEl) this.emptyEl.hidden = hasWorkspace;
    if (this.overviewEl) this.overviewEl.hidden = !hasWorkspace || this.activeView !== "overview";
    if (this.memmapEl) this.memmapEl.hidden = !hasWorkspace || this.activeView !== "memmap";
  }

  private syncSnapshot(): void {
    const snap = this.snapshot;
    if (!snap) return;
    const locale = this.locale;

    this.ensureShell(locale);
    this.updateSessionPulse();
    this.syncViewVisibility();

    if (!snap.workspaceRoot) return;

    if (this.activeView === "memmap") {
      if (this.memmapEl) this.memoryMapView.render(this.memmapEl, snap, locale);
    } else if (this.overviewEl) {
      this.overviewView.update(this.overviewEl, snap, locale);
    }
  }

  private updateSessionPulse(): void {
    const btn = this.pulseBtn;
    const snap = this.snapshot;
    if (!btn || !snap) return;
    const s = snap.session;
    const locale = this.locale;
    const nextClass = `hi-pulse-btn${s.connected ? " is-live" : s.daemonOnline ? " is-idle" : ""}`;
    if (btn.className !== nextClass) btn.className = nextClass;
    const label = s.connected
      ? [s.probeKind || "Probe", s.device, s.speedKhz ? `${s.speedKhz / 1000} MHz` : null]
          .filter(Boolean)
          .join(" ")
      : s.daemonOnline
        ? tInfo(locale, "sessionDaemonIdle")
        : tInfo(locale, "sessionOffline");
    const html = `${ICONS.dot(s.connected)}<span class="hi-mono">${escapeHtml(label)}</span>`;
    if (btn.innerHTML !== html) btn.innerHTML = html;
    if (this.pulsePopover) {
      fillSessionDetails(this.pulsePopover, s, locale, post);
    }
  }

  private toggleSessionPopover(): void {
    if (this.sessionPopoverOpen) {
      this.closeSessionPopover();
      return;
    }
    const snap = this.snapshot;
    const anchor = this.pulseBtn;
    if (!snap || !anchor) return;
    this.sessionPopoverOpen = true;
    const pop = document.createElement("div");
    pop.className = "hi-session-popover";
    fillSessionDetails(pop, snap.session, this.locale, post);
    document.body.append(pop);
    const rect = anchor.getBoundingClientRect();
    const popWidth = Math.min(296, Math.max(200, window.innerWidth - 16));
    pop.style.width = `${popWidth}px`;
    pop.style.top = `${rect.bottom + 4}px`;
    pop.style.left = `${Math.max(8, Math.min(rect.left, window.innerWidth - popWidth - 8))}px`;
    this.pulsePopover = pop;
  }

  private closeSessionPopover(): void {
    this.sessionPopoverOpen = false;
    this.pulsePopover?.remove();
    this.pulsePopover = null;
  }

  private showToast(toast: InfoToast): void {
    if (!this.toastEl) return;
    if (this.toastTimer) window.clearTimeout(this.toastTimer);
    this.toastEl.hidden = false;
    this.toastEl.className = `hi-toast${toast.tone === "error" ? " is-error" : ""}`;
    this.toastEl.replaceChildren();

    const msg = document.createElement("span");
    msg.textContent = toast.message;
    this.toastEl.append(msg);

    if (toast.canUndo) {
      const undoBtn = document.createElement("button");
      undoBtn.type = "button";
      undoBtn.className = "hi-link-btn";
      undoBtn.textContent = tInfo(this.locale, "undo");
      undoBtn.onclick = () => {
        if (this.toastEl) this.toastEl.hidden = true;
        post({ type: "undoLastWrite" });
      };
      this.toastEl.append(undoBtn);
    }

    this.toastTimer = window.setTimeout(() => {
      if (this.toastEl) this.toastEl.hidden = true;
    }, 3500);
  }
}

new InfoApp();
