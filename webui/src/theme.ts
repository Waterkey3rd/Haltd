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

type PresetCore = Omit<CanvasTheme, "kind" | "isLight" | "isHighContrast" | "bg" | "plotBg">;

const CANVAS_PRESETS: Record<
  ThemeKind,
  PresetCore & { bgFallback: string; plotFallback: string; useMutedAxis?: boolean }
> = {
  dark: {
    bgFallback: "#1e1f22",
    plotFallback: "#18191c",
    useMutedAxis: true,
    axisStroke: "#9aa0a6",
    gridMajor: "rgba(255, 255, 255, 0.10)",
    gridMinor: "rgba(255, 255, 255, 0.04)",
    tickStroke: "rgba(255, 255, 255, 0.20)",
    crosshair: "rgba(220, 223, 228, 0.55)",
    sampleCursor: "#fcc419",
    pinColor: "#20c997",
    cursorA: "#4dabf7",
    cursorB: "#ff8787",
    cursorSpanFill: "rgba(77, 171, 247, 0.08)",
    hoverBoxBg: "rgba(24, 26, 31, 0.94)",
    hoverBoxBorder: "rgba(255, 255, 255, 0.22)",
    hoverBoxText: "#e6edf3",
    haltFill: "rgba(255, 100, 100, 0.12)",
    haltStroke: "rgba(255, 107, 107, 0.45)",
    faultColor: "#ff6b6b",
    resetColor: "#ffd43b",
    reloadColor: "#4dabf7",
    samplingColor: "#51cf66",
    selectionFill: "rgba(77, 171, 247, 0.16)",
    selectionStroke: "#4dabf7",
    badgeText: "#111315",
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
    bgFallback: "#f8f9fa",
    plotFallback: "#ffffff",
    useMutedAxis: true,
    axisStroke: "#57606a",
    gridMajor: "rgba(31, 35, 40, 0.11)",
    gridMinor: "rgba(31, 35, 40, 0.05)",
    tickStroke: "rgba(31, 35, 40, 0.28)",
    crosshair: "rgba(31, 35, 40, 0.55)",
    sampleCursor: "#d97706",
    pinColor: "#099268",
    cursorA: "#0969da",
    cursorB: "#cf222e",
    cursorSpanFill: "rgba(9, 105, 218, 0.08)",
    hoverBoxBg: "rgba(255, 255, 255, 0.94)",
    hoverBoxBorder: "rgba(31, 35, 40, 0.28)",
    hoverBoxText: "#1f2328",
    haltFill: "rgba(207, 34, 46, 0.09)",
    haltStroke: "rgba(207, 34, 46, 0.4)",
    faultColor: "#cf222e",
    resetColor: "#bc4c00",
    reloadColor: "#0969da",
    samplingColor: "#1a7f37",
    selectionFill: "rgba(9, 105, 218, 0.14)",
    selectionStroke: "#0969da",
    badgeText: "#ffffff",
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
    bgFallback: "#000000",
    plotFallback: "#000000",
    axisStroke: "#ffffff",
    gridMajor: "rgba(255, 255, 255, 0.35)",
    gridMinor: "rgba(255, 255, 255, 0.18)",
    tickStroke: "rgba(255, 255, 255, 0.55)",
    crosshair: "rgba(255, 255, 255, 0.85)",
    sampleCursor: "#facc15",
    pinColor: "#2dd4bf",
    cursorA: "#38bdf8",
    cursorB: "#fb7185",
    cursorSpanFill: "rgba(56, 189, 248, 0.14)",
    hoverBoxBg: "rgba(0, 0, 0, 0.95)",
    hoverBoxBorder: "#ffffff",
    hoverBoxText: "#ffffff",
    haltFill: "rgba(255, 80, 80, 0.18)",
    haltStroke: "rgba(255, 100, 100, 0.75)",
    faultColor: "#ff5555",
    resetColor: "#facc15",
    reloadColor: "#38bdf8",
    samplingColor: "#4ade80",
    selectionFill: "rgba(56, 189, 248, 0.22)",
    selectionStroke: "#38bdf8",
    badgeText: "#000000",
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
    bgFallback: "#ffffff",
    plotFallback: "#ffffff",
    axisStroke: "#000000",
    gridMajor: "rgba(0, 0, 0, 0.35)",
    gridMinor: "rgba(0, 0, 0, 0.18)",
    tickStroke: "rgba(0, 0, 0, 0.55)",
    crosshair: "rgba(0, 0, 0, 0.75)",
    sampleCursor: "#9a5b00",
    pinColor: "#00664d",
    cursorA: "#004a99",
    cursorB: "#a80000",
    cursorSpanFill: "rgba(0, 74, 153, 0.12)",
    hoverBoxBg: "rgba(255, 255, 255, 0.96)",
    hoverBoxBorder: "#000000",
    hoverBoxText: "#000000",
    haltFill: "rgba(180, 0, 0, 0.14)",
    haltStroke: "rgba(180, 0, 0, 0.65)",
    faultColor: "#b30000",
    resetColor: "#995400",
    reloadColor: "#005a9e",
    samplingColor: "#0f6620",
    selectionFill: "rgba(0, 74, 153, 0.18)",
    selectionStroke: "#004a99",
    badgeText: "#ffffff",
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
  if (body.classList.contains("vscode-dark")) return "dark";
  return null;
}

function detectSystemKind(): ThemeKind {
  const light = Boolean(window.matchMedia?.("(prefers-color-scheme: light)").matches);
  if (window.matchMedia?.("(prefers-contrast: more)").matches) {
    return light ? "hc-light" : "hc-dark";
  }
  return light ? "light" : "dark";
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
      const raw = sessionStorage.getItem(CACHE_KEY);
      if (raw) {
        const cached = JSON.parse(raw) as {
          kind?: string;
          vars?: Record<string, string>;
          themeName?: string;
        };
        const cachedKind = parseThemeKind(cached.kind);
        if (cachedKind) this.vscodeKind = cachedKind;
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
      if (
        saved === "auto" ||
        saved === "dark" ||
        saved === "light" ||
        saved === "hc-dark" ||
        saved === "hc-light"
      ) {
        this.preference = saved;
      }
    } catch {
      // Ignore storage restrictions
    }

    this.vscodeKind = detectDomVscodeKind() ?? this.vscodeKind;
    this.apply();
    this.setupListeners();
  }

  getPreference(): ThemePreference {
    return this.preference;
  }

  getActiveKind(): ThemeKind {
    return this.activeKind;
  }

  getVscodeThemeName(): string | null {
    return this.vscodeThemeName;
  }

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
    const preset = CANVAS_PRESETS[kind];
    const style = getComputedStyle(document.documentElement);
    const css = (name: string, fallback: string) => style.getPropertyValue(name).trim() || fallback;
    const { bgFallback, plotFallback, useMutedAxis, ...rest } = preset;
    return {
      ...rest,
      kind,
      isLight: kind === "light" || kind === "hc-light",
      isHighContrast: kind === "hc-dark" || kind === "hc-light",
      bg: css("--bg", bgFallback),
      plotBg: css("--plot-bg", plotFallback),
      axisStroke: useMutedAxis ? css("--muted", rest.axisStroke) : rest.axisStroke,
    };
  }

  private resolveKind(): ThemeKind {
    if (this.preference !== "auto") return this.preference;
    return this.vscodeKind ?? detectDomVscodeKind() ?? detectSystemKind();
  }

  private apply(): void {
    const nextKind = this.resolveKind();
    this.activeKind = nextKind;
    const root = document.documentElement;
    root.dataset.theme = nextKind;
    root.style.colorScheme = nextKind === "light" || nextKind === "hc-light" ? "light" : "dark";

    const useVsVars = this.preference === "auto" && this.vscodeKind !== null;
    const appliedVars: Record<string, string> = {};
    for (const targetVar of Object.values(VSCODE_VAR_MAP)) {
      root.style.removeProperty(targetVar);
    }
    if (useVsVars) {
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
    for (const listener of this.listeners) {
      listener(canvasTheme);
    }
  }

  private setupListeners(): void {
    window.addEventListener("message", (event) => {
      const data = event.data;
      if (!data || typeof data !== "object" || data.type !== "haltd:vscode-theme") return;
      const kind = parseThemeKind(data.kind);
      if (kind) this.vscodeKind = kind;
      if (typeof data.themeName === "string") this.vscodeThemeName = data.themeName;
      if (data.vars && typeof data.vars === "object") {
        this.vscodeVars = data.vars as Record<string, string>;
      }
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
