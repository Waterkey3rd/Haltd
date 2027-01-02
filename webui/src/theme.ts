/**
 * Theme manager for Haltd WebUI (Timeline, Console, Live Watch, Info).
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

const VSCODE_VAR_MAP: ReadonlyArray<[string, string]> = [
  ["--vscode-editor-background", "--vs-editor-bg"],
  ["--vscode-editor-foreground", "--vs-editor-fg"],
  ["--vscode-sideBar-background", "--vs-sidebar-bg"],
  ["--vscode-sideBar-foreground", "--vs-sidebar-fg"],
  ["--vscode-sideBarSectionHeader-background", "--vs-header-bg"],
  ["--vscode-panel-border", "--vs-border"],
  ["--vscode-widget-border", "--vs-widget-border"],
  ["--vscode-input-background", "--vs-input-bg"],
  ["--vscode-input-foreground", "--vs-input-fg"],
  ["--vscode-input-border", "--vs-input-border"],
  ["--vscode-button-background", "--vs-btn-bg"],
  ["--vscode-button-foreground", "--vs-btn-fg"],
  ["--vscode-button-hoverBackground", "--vs-btn-hover-bg"],
  ["--vscode-focusBorder", "--vs-focus-border"],
  ["--vscode-descriptionForeground", "--vs-muted"],
  ["--vscode-errorForeground", "--vs-danger"],
  ["--vscode-editorWarning-foreground", "--vs-warning"],
  ["--vscode-list-hoverBackground", "--vs-hover-bg"],
  ["--vscode-badge-background", "--vs-badge-bg"],
  ["--vscode-badge-foreground", "--vs-badge-fg"],
  ["--vscode-font-family", "--vs-font-sans"],
  ["--vscode-editor-font-family", "--vs-font-mono"],
];

// [bg, plot, axis, gridRgb, gridA, crosshair, hoverBg, hoverBorder, hoverText, badgeText, curA, curARgb, curB, sample, pin, fault, haltRgb, reset, reload, sampling, paletteStr]
type SpecTuple = readonly [
  string,
  string,
  string,
  string,
  readonly [number, number, number],
  string,
  string,
  string,
  string,
  string,
  string,
  string,
  string,
  string,
  string,
  string,
  string,
  string,
  string,
  string,
  string,
];

const SPECS: Record<ThemeKind, SpecTuple> = {
  dark: [
    "#1e1f22",
    "#18191c",
    "#9aa0a6",
    "255,255,255",
    [0.1, 0.04, 0.2],
    "rgba(220,223,228,0.55)",
    "rgba(24,26,31,0.94)",
    "rgba(255,255,255,0.22)",
    "#e6edf3",
    "#111315",
    "#4dabf7",
    "77,171,247",
    "#ff8787",
    "#fcc419",
    "#20c997",
    "#ff6b6b",
    "255,107,107",
    "#ffd43b",
    "#4dabf7",
    "#51cf66",
    "#4dabf7 #ff922b #51cf66 #f06595 #ffd43b #b197fc #20c997 #ff6b6b #3bc9db #94d82d",
  ],
  light: [
    "#f8f9fa",
    "#ffffff",
    "#57606a",
    "31,35,40",
    [0.11, 0.05, 0.28],
    "rgba(31,35,40,0.55)",
    "rgba(255,255,255,0.94)",
    "rgba(31,35,40,0.28)",
    "#1f2328",
    "#ffffff",
    "#0969da",
    "9,105,218",
    "#cf222e",
    "#d97706",
    "#099268",
    "#cf222e",
    "207,34,46",
    "#bc4c00",
    "#0969da",
    "#1a7f37",
    "#1971c2 #d9480f #2b8a3e #c2255c #e67700 #6741d9 #099268 #c92a2a #0c8599 #5c940d",
  ],
  "hc-dark": [
    "#000000",
    "#000000",
    "#ffffff",
    "255,255,255",
    [0.35, 0.18, 0.55],
    "rgba(255,255,255,0.85)",
    "rgba(0,0,0,0.95)",
    "#ffffff",
    "#ffffff",
    "#000000",
    "#38bdf8",
    "56,189,248",
    "#fb7185",
    "#facc15",
    "#2dd4bf",
    "#ff5555",
    "255,90,90",
    "#facc15",
    "#38bdf8",
    "#4ade80",
    "#38bdf8 #fb923c #4ade80 #f472b6 #facc15 #c084fc #2dd4bf #f87171 #22d3ee #a3e635",
  ],
  "hc-light": [
    "#ffffff",
    "#ffffff",
    "#000000",
    "0,0,0",
    [0.35, 0.18, 0.55],
    "rgba(0,0,0,0.75)",
    "rgba(255,255,255,0.96)",
    "#000000",
    "#000000",
    "#ffffff",
    "#004a99",
    "0,74,153",
    "#a80000",
    "#9a5b00",
    "#00664d",
    "#b30000",
    "180,0,0",
    "#995400",
    "#005a9e",
    "#0f6620",
    "#004a99 #b33600 #0f6620 #990f4b #8c5000 #4a1fb8 #00664d #a80000 #005f73 #3b6e00",
  ],
};

function parseThemeKind(raw: string | null | undefined): ThemeKind | null {
  if (!raw) return null;
  const v = raw.toLowerCase().trim();
  if (v === "hc-light" || v.includes("high-contrast-light")) return "hc-light";
  if (v === "hc-dark" || v === "hc" || v.includes("high-contrast")) return "hc-dark";
  if (v === "light" || v.includes("vscode-light")) return "light";
  return v === "dark" || v.includes("vscode-dark") ? "dark" : null;
}

function detectDomVscodeKind(): ThemeKind | null {
  const b = document.body;
  if (!b) return null;
  return (
    parseThemeKind(b.dataset.vscodeThemeKind) ??
    (b.classList.contains("vscode-high-contrast-light")
      ? "hc-light"
      : b.classList.contains("vscode-high-contrast")
        ? "hc-dark"
        : b.classList.contains("vscode-light")
          ? "light"
          : b.classList.contains("vscode-dark")
            ? "dark"
            : null)
  );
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
    } catch {}
    const params = new URLSearchParams(window.location.search);
    this.vscodeKind =
      parseThemeKind(params.get("theme") ?? params.get("vscodeTheme")) ?? this.vscodeKind;
    try {
      const saved = localStorage.getItem(STORAGE_KEY) as ThemePreference | null;
      if (saved && ["auto", "dark", "light", "hc-dark", "hc-light"].includes(saved)) {
        this.preference = saved;
      }
    } catch {}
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
    } catch {}
    this.apply();
  }

  onChange(listener: (theme: CanvasTheme) => void): () => void {
    this.listeners.add(listener);
    return () => this.listeners.delete(listener);
  }

  getCanvasTheme(exportKind?: ThemeKind): CanvasTheme {
    const kind = exportKind ?? this.activeKind;
    const [
      bg,
      plot,
      axis,
      gridRgb,
      gridA,
      crosshair,
      hoverBoxBg,
      hoverBoxBorder,
      hoverBoxText,
      badgeText,
      cursorA,
      curARgb,
      cursorB,
      sampleCursor,
      pinColor,
      faultColor,
      haltRgb,
      resetColor,
      reloadColor,
      samplingColor,
      paletteStr,
    ] = SPECS[kind];
    const isLight = kind === "light" || kind === "hc-light";
    const isHighContrast = kind === "hc-dark" || kind === "hc-light";
    const style = exportKind ? null : getComputedStyle(document.documentElement);
    const css = (name: string, fb: string) => style?.getPropertyValue(name).trim() || fb;
    return {
      kind,
      isLight,
      isHighContrast,
      bg: css("--bg", bg),
      plotBg: css("--plot-bg", plot),
      axisStroke: isHighContrast ? axis : css("--muted", axis),
      gridMajor: `rgba(${gridRgb},${gridA[0]})`,
      gridMinor: `rgba(${gridRgb},${gridA[1]})`,
      tickStroke: `rgba(${gridRgb},${gridA[2]})`,
      crosshair,
      sampleCursor,
      pinColor,
      cursorA,
      cursorB,
      cursorSpanFill: `rgba(${curARgb},${isHighContrast ? 0.13 : 0.08})`,
      hoverBoxBg,
      hoverBoxBorder,
      hoverBoxText,
      haltFill: `rgba(${haltRgb},${isHighContrast ? 0.16 : isLight ? 0.09 : 0.12})`,
      haltStroke: `rgba(${haltRgb},${isHighContrast ? 0.7 : 0.45})`,
      faultColor,
      resetColor,
      reloadColor,
      samplingColor,
      selectionFill: `rgba(${curARgb},${isHighContrast ? 0.2 : 0.15})`,
      selectionStroke: cursorA,
      badgeText,
      palette: paletteStr.split(" "),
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
    for (const [, localVar] of VSCODE_VAR_MAP) root.style.removeProperty(localVar);
    if (this.preference === "auto" && this.vscodeKind !== null) {
      for (const [vsVar, localVar] of VSCODE_VAR_MAP) {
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
    } catch {}

    const sig = `${nextKind}|${JSON.stringify(appliedVars)}`;
    if (sig === this.lastApplySig) return;
    this.lastApplySig = sig;
    const theme = this.getCanvasTheme();
    for (const listener of this.listeners) listener(theme);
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
      const req = () => {
        try {
          window.parent.postMessage({ type: "haltd:request-theme" }, "*");
        } catch {}
      };
      req();
      window.addEventListener("load", req, { once: true });
      document.addEventListener("visibilitychange", () => !document.hidden && req());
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

    const onSys = () => {
      if (this.preference === "auto" && !this.vscodeKind) this.apply();
    };
    window.matchMedia?.("(prefers-color-scheme: light)").addEventListener?.("change", onSys);
    window.matchMedia?.("(prefers-contrast: more)").addEventListener?.("change", onSys);
  }
}
