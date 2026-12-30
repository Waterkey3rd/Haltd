/**
 * Theme manager for Haltd WebUI (Timeline, RTT, Live Watch, Info).
 * Follows VS Code active theme (iframe postMessage or body classes) or OS prefers-color-scheme.
 */

export type ThemeKind = "dark" | "light" | "hc-dark" | "hc-light";
export type ThemePreference = "auto" | ThemeKind;

export interface CanvasTheme {
  kind: ThemeKind;
  isLight: boolean;
  isHighContrast: boolean;
  bg: string;
  plotBg: string;
  axisStroke: string;
  gridMajor: string;
  gridMinor: string;
  tickStroke: string;
  crosshair: string;
  sampleCursor: string;
  pinColor: string;
  cursorA: string;
  cursorB: string;
  cursorSpanFill: string;
  hoverBoxBg: string;
  hoverBoxBorder: string;
  hoverBoxText: string;
  haltFill: string;
  haltStroke: string;
  faultColor: string;
  resetColor: string;
  reloadColor: string;
  samplingColor: string;
  selectionFill: string;
  selectionStroke: string;
  badgeText: string;
  palette: string[];
}

const STORAGE_KEY = "haltd.timeline.themePref";
const CACHE_KEY = "haltd.themeCache";

const VSCODE_VAR_MAP: Record<string, string> = {
  "--vscode-editor-background": "--vs-editor-bg",
  "--vscode-editor-foreground": "--vs-editor-fg",
  "--vscode-sideBar-background": "--vs-sidebar-bg",
  "--vscode-sideBar-foreground": "--vs-sidebar-fg",
  "--vscode-sideBarSectionHeader-background": "--vs-header-bg",
  "--vscode-panel-border": "--vs-border",
  "--vscode-widget-border": "--vs-widget-border",
  "--vscode-input-background": "--vs-input-bg",
  "--vscode-input-foreground": "--vs-input-fg",
  "--vscode-input-border": "--vs-input-border",
  "--vscode-button-background": "--vs-btn-bg",
  "--vscode-button-foreground": "--vs-btn-fg",
  "--vscode-button-hoverBackground": "--vs-btn-hover-bg",
  "--vscode-focusBorder": "--vs-focus-border",
  "--vscode-descriptionForeground": "--vs-muted",
  "--vscode-errorForeground": "--vs-danger",
  "--vscode-editorWarning-foreground": "--vs-warning",
  "--vscode-list-hoverBackground": "--vs-hover-bg",
  "--vscode-badge-background": "--vs-badge-bg",
  "--vscode-badge-foreground": "--vs-badge-fg",
  "--vscode-font-family": "--vs-font-sans",
  "--vscode-editor-font-family": "--vs-font-mono",
};

interface ThemeSpec {
  bg: string;
  plot: string;
  axis: string;
  gridRgb: string;
  gridA: [number, number, number];
  crosshair: string;
  hoverBg: string;
  hoverBorder: string;
  hoverText: string;
  badgeText: string;
  curA: string;
  curARgb: string;
  curB: string;
  sample: string;
  pin: string;
  fault: string;
  haltRgb: string;
  reset: string;
  reload: string;
  sampling: string;
  palette: string[];
}

const SPECS: Record<ThemeKind, ThemeSpec> = {
  dark: {
    bg: "#1e1f22",
    plot: "#18191c",
    axis: "#9aa0a6",
    gridRgb: "255,255,255",
    gridA: [0.1, 0.04, 0.2],
    crosshair: "rgba(220,223,228,0.55)",
    hoverBg: "rgba(24,26,31,0.94)",
    hoverBorder: "rgba(255,255,255,0.22)",
    hoverText: "#e6edf3",
    badgeText: "#111315",
    curA: "#4dabf7",
    curARgb: "77,171,247",
    curB: "#ff8787",
    sample: "#fcc419",
    pin: "#20c997",
    fault: "#ff6b6b",
    haltRgb: "255,107,107",
    reset: "#ffd43b",
    reload: "#4dabf7",
    sampling: "#51cf66",
    palette: [
      "#4dabf7",
      "#ff922b",
      "#51cf66",
      "#f06595",
      "#ffd43b",
      "#b197fc",
      "#20c997",
      "#ff6b6b",
      "#3bc9db",
      "#94d82d",
    ],
  },
  light: {
    bg: "#f8f9fa",
    plot: "#ffffff",
    axis: "#57606a",
    gridRgb: "31,35,40",
    gridA: [0.11, 0.05, 0.28],
    crosshair: "rgba(31,35,40,0.55)",
    hoverBg: "rgba(255,255,255,0.94)",
    hoverBorder: "rgba(31,35,40,0.28)",
    hoverText: "#1f2328",
    badgeText: "#ffffff",
    curA: "#0969da",
    curARgb: "9,105,218",
    curB: "#cf222e",
    sample: "#d97706",
    pin: "#099268",
    fault: "#cf222e",
    haltRgb: "207,34,46",
    reset: "#bc4c00",
    reload: "#0969da",
    sampling: "#1a7f37",
    palette: [
      "#1971c2",
      "#d9480f",
      "#2b8a3e",
      "#c2255c",
      "#e67700",
      "#6741d9",
      "#099268",
      "#c92a2a",
      "#0c8599",
      "#5c940d",
    ],
  },
  "hc-dark": {
    bg: "#000000",
    plot: "#000000",
    axis: "#ffffff",
    gridRgb: "255,255,255",
    gridA: [0.35, 0.18, 0.55],
    crosshair: "rgba(255,255,255,0.85)",
    hoverBg: "rgba(0,0,0,0.95)",
    hoverBorder: "#ffffff",
    hoverText: "#ffffff",
    badgeText: "#000000",
    curA: "#38bdf8",
    curARgb: "56,189,248",
    curB: "#fb7185",
    sample: "#facc15",
    pin: "#2dd4bf",
    fault: "#ff5555",
    haltRgb: "255,90,90",
    reset: "#facc15",
    reload: "#38bdf8",
    sampling: "#4ade80",
    palette: [
      "#38bdf8",
      "#fb923c",
      "#4ade80",
      "#f472b6",
      "#facc15",
      "#c084fc",
      "#2dd4bf",
      "#f87171",
      "#22d3ee",
      "#a3e635",
    ],
  },
  "hc-light": {
    bg: "#ffffff",
    plot: "#ffffff",
    axis: "#000000",
    gridRgb: "0,0,0",
    gridA: [0.35, 0.18, 0.55],
    crosshair: "rgba(0,0,0,0.75)",
    hoverBg: "rgba(255,255,255,0.96)",
    hoverBorder: "#000000",
    hoverText: "#000000",
    badgeText: "#ffffff",
    curA: "#004a99",
    curARgb: "0,74,153",
    curB: "#a80000",
    sample: "#9a5b00",
    pin: "#00664d",
    fault: "#b30000",
    haltRgb: "180,0,0",
    reset: "#995400",
    reload: "#005a9e",
    sampling: "#0f6620",
    palette: [
      "#004a99",
      "#b33600",
      "#0f6620",
      "#990f4b",
      "#8c5000",
      "#4a1fb8",
      "#00664d",
      "#a80000",
      "#005f73",
      "#3b6e00",
    ],
  },
};

function parseThemeKind(raw: string | null | undefined): ThemeKind | null {
  if (!raw) return null;
  const v = raw.toLowerCase().trim();
  if (v === "hc-light" || v.includes("high-contrast-light")) return "hc-light";
  if (v === "hc-dark" || v === "hc" || v.includes("high-contrast")) return "hc-dark";
  if (v === "light" || v.includes("vscode-light")) return "light";
  if (v === "dark" || v.includes("vscode-dark")) return "dark";
  return null;
}

function detectDomVscodeKind(): ThemeKind | null {
  const body = document.body;
  if (!body) return null;
  const parsed = parseThemeKind(body.dataset.vscodeThemeKind);
  if (parsed) return parsed;
  if (body.classList.contains("vscode-high-contrast-light")) return "hc-light";
  if (body.classList.contains("vscode-high-contrast")) return "hc-dark";
  if (body.classList.contains("vscode-light")) return "light";
  return body.classList.contains("vscode-dark") ? "dark" : null;
}

function detectSystemKind(): ThemeKind {
  const light = Boolean(window.matchMedia?.("(prefers-color-scheme: light)").matches);
  const hc = Boolean(window.matchMedia?.("(prefers-contrast: more)").matches);
  return hc ? (light ? "hc-light" : "hc-dark") : light ? "light" : "dark";
}

export class ThemeManager {
  private preference: ThemePreference = "auto";
  private vscodeKind: ThemeKind | null = null;
  private vscodeThemeName: string | null = null;
  private vscodeVars: Record<string, string> = {};
  private activeKind: ThemeKind = "dark";
  private lastApplySig = "";
  private readonly listeners = new Set<(theme: CanvasTheme) => void>();

  constructor() {
    try {
      const cached = JSON.parse(sessionStorage.getItem(CACHE_KEY) || "null") as {
        kind?: string;
        vars?: Record<string, string>;
        themeName?: string;
      } | null;
      if (cached) {
        this.vscodeKind = parseThemeKind(cached.kind) ?? this.vscodeKind;
        if (cached.vars && typeof cached.vars === "object") this.vscodeVars = cached.vars;
        if (typeof cached.themeName === "string") this.vscodeThemeName = cached.themeName;
      }
    } catch {
      // Ignore storage restrictions
    }
    const params = new URLSearchParams(window.location.search);
    this.vscodeKind =
      parseThemeKind(params.get("theme") ?? params.get("vscodeTheme")) ?? this.vscodeKind;
    try {
      const saved = localStorage.getItem(STORAGE_KEY) as ThemePreference | null;
      if (saved && ["auto", "dark", "light", "hc-dark", "hc-light"].includes(saved)) {
        this.preference = saved;
      }
    } catch {
      // Ignore storage restrictions
    }
    this.vscodeKind = detectDomVscodeKind() ?? this.vscodeKind;
    this.apply();
    this.setupListeners();
  }

  getPreference = (): ThemePreference => this.preference;
  getActiveKind = (): ThemeKind => this.activeKind;
  getVscodeThemeName = (): string | null => this.vscodeThemeName;

  setPreference(pref: ThemePreference): void {
    this.preference = pref;
    try {
      localStorage.setItem(STORAGE_KEY, pref);
    } catch {
      // Ignore storage restrictions
    }
    this.apply();
  }

  onChange(listener: (theme: CanvasTheme) => void): () => void {
    this.listeners.add(listener);
    return () => this.listeners.delete(listener);
  }

  getCanvasTheme(): CanvasTheme {
    const kind = this.activeKind;
    const s = SPECS[kind];
    const isLight = kind === "light" || kind === "hc-light";
    const isHighContrast = kind === "hc-dark" || kind === "hc-light";
    const style = getComputedStyle(document.documentElement);
    const css = (name: string, fallback: string) => style.getPropertyValue(name).trim() || fallback;
    return {
      kind,
      isLight,
      isHighContrast,
      bg: css("--bg", s.bg),
      plotBg: css("--plot-bg", s.plot),
      axisStroke: isHighContrast ? s.axis : css("--muted", s.axis),
      gridMajor: `rgba(${s.gridRgb},${s.gridA[0]})`,
      gridMinor: `rgba(${s.gridRgb},${s.gridA[1]})`,
      tickStroke: `rgba(${s.gridRgb},${s.gridA[2]})`,
      crosshair: s.crosshair,
      sampleCursor: s.sample,
      pinColor: s.pin,
      cursorA: s.curA,
      cursorB: s.curB,
      cursorSpanFill: `rgba(${s.curARgb},${isHighContrast ? 0.13 : 0.08})`,
      hoverBoxBg: s.hoverBg,
      hoverBoxBorder: s.hoverBorder,
      hoverBoxText: s.hoverText,
      haltFill: `rgba(${s.haltRgb},${isHighContrast ? 0.16 : isLight ? 0.09 : 0.12})`,
      haltStroke: `rgba(${s.haltRgb},${isHighContrast ? 0.7 : 0.45})`,
      faultColor: s.fault,
      resetColor: s.reset,
      reloadColor: s.reload,
      samplingColor: s.sampling,
      selectionFill: `rgba(${s.curARgb},${isHighContrast ? 0.2 : 0.15})`,
      selectionStroke: s.curA,
      badgeText: s.badgeText,
      palette: s.palette,
    };
  }

  private apply(): void {
    const nextKind =
      this.preference !== "auto"
        ? this.preference
        : (this.vscodeKind ?? detectDomVscodeKind() ?? detectSystemKind());
    this.activeKind = nextKind;
    const root = document.documentElement;
    root.dataset.theme = nextKind;
    root.style.colorScheme = nextKind === "light" || nextKind === "hc-light" ? "light" : "dark";

    const appliedVars: Record<string, string> = {};
    for (const targetVar of Object.values(VSCODE_VAR_MAP)) root.style.removeProperty(targetVar);
    if (this.preference === "auto" && this.vscodeKind !== null) {
      for (const [vsVar, localVar] of Object.entries(VSCODE_VAR_MAP)) {
        const value = this.vscodeVars[vsVar];
        if (value) {
          root.style.setProperty(localVar, value);
          appliedVars[localVar] = value;
        }
      }
      root.dataset.vscodeSynced = "true";
    } else {
      delete root.dataset.vscodeSynced;
    }

    try {
      sessionStorage.setItem(
        CACHE_KEY,
        JSON.stringify({
          kind: this.vscodeKind ?? nextKind,
          vars: this.vscodeVars,
          themeName: this.vscodeThemeName ?? "",
          appliedVars,
        }),
      );
    } catch {
      // Ignore storage restrictions
    }

    const sig = `${nextKind}|${JSON.stringify(appliedVars)}`;
    if (sig === this.lastApplySig) return;
    this.lastApplySig = sig;
    const canvasTheme = this.getCanvasTheme();
    for (const listener of this.listeners) listener(canvasTheme);
  }

  private setupListeners(): void {
    window.addEventListener("message", (event) => {
      const data = event.data;
      if (!data || typeof data !== "object" || data.type !== "haltd:vscode-theme") return;
      const kind = parseThemeKind(data.kind);
      if (kind) this.vscodeKind = kind;
      if (typeof data.themeName === "string") this.vscodeThemeName = data.themeName;
      if (data.vars && typeof data.vars === "object")
        this.vscodeVars = data.vars as Record<string, string>;
      this.apply();
    });

    if (window.parent && window.parent !== window) {
      const requestTheme = () => {
        try {
          window.parent.postMessage({ type: "haltd:request-theme" }, "*");
        } catch {
          // Ignore cross-origin frame errors
        }
      };
      requestTheme();
      window.addEventListener("load", requestTheme, { once: true });
      document.addEventListener("visibilitychange", () => {
        if (!document.hidden) requestTheme();
      });
    }

    if (document.body) {
      new MutationObserver(() => {
        const domKind = detectDomVscodeKind();
        if (domKind && domKind !== this.vscodeKind) {
          this.vscodeKind = domKind;
          this.apply();
        }
      }).observe(document.body, {
        attributes: true,
        attributeFilter: ["class", "data-vscode-theme-kind", "data-vscode-theme-name"],
      });
    }

    const onSystemChange = () => {
      if (this.preference === "auto" && !this.vscodeKind) this.apply();
    };
    window
      .matchMedia?.("(prefers-color-scheme: light)")
      .addEventListener?.("change", onSystemChange);
    window.matchMedia?.("(prefers-contrast: more)").addEventListener?.("change", onSystemChange);
  }
}
