/**
 * Unified sandboxed plugin UI host (`PluginHostBridge` + docked drawer tabs).
 *
 * Enforces `<iframe sandbox="allow-scripts">` (opaque origin, no `allow-same-origin`)
 * and manifest-declared `allowedRpcs` whitelisting across BOTH docked drawer tabs
 * (`slot: "drawer"`, e.g. built-in FFT or third-party Spectrogram) and modal dialogs
 * (`slot: "dialog" | "panel"`).
 */

import type { Client, SpectrumResult } from "../client";
import { getLocale, t } from "../i18n";
import type { CanvasTheme } from "../theme";
import { spanSeconds } from "./math";
import { colorOf, type TimelineState } from "./state";

// Keep the bridge read-only even when connected to an older daemon.
const READ_ONLY_UI_RPCS = new Set([
  "timeline.list",
  "timeline.query",
  "analysis.spectrum",
  "source.list",
  "source.derivedOverlays",
]);

export function isPluginRpcAllowed(method: string, allowedRpcs: readonly string[]): boolean {
  return READ_ONLY_UI_RPCS.has(method) && allowedRpcs.includes(method);
}

export type PluginUiSlot = "dialog" | "drawer" | "panel";

export interface PluginUiEntry {
  id: string;
  title: string;
  uiUrl: string;
  slot: PluginUiSlot;
  allowedRpcs: string[];
}

export type HostContextReason = "init" | "series" | "view" | "cursors" | "theme" | "live";

export interface HostContextSeries {
  seriesId: number;
  name: string;
  color: string;
  actualMode: string;
}

export interface HostContextSnapshot {
  type: "haltd:context";
  locale: string;
  themeKind: string;
  canvasTheme: CanvasTheme;
  cssVars: Record<string, string>;
  series: HostContextSeries[];
  selectedSeriesId: number | null;
  viewRange: { t0Sec: number; t1Sec: number };
  cursors: { sSec: number | null; aSec: number | null; bSec: number | null };
  reason: HostContextReason;
}

export interface PluginHostActions {
  jumpToTime(tSec: number): void;
  focusSpan(startSec: number, endSec: number): void;
}

const HOST_CSS_VARS = [
  "--bg",
  "--plot-bg",
  "--panel",
  "--panel-header",
  "--panel-elevated",
  "--border",
  "--widget-border",
  "--text",
  "--text-strong",
  "--muted",
  "--input-bg",
  "--input-fg",
  "--input-border",
  "--hover-bg",
  "--accent",
  "--accent-soft",
  "--btn-bg",
  "--btn-fg",
  "--warning",
  "--danger",
  "--font-mono",
  "--font-sans",
] as const;

const LIVE_TICK_MIN_INTERVAL_MS = 250;

export function readHostThemeCssVars(): Record<string, string> {
  const vars: Record<string, string> = {};
  if (typeof document === "undefined" || typeof getComputedStyle !== "function") {
    return vars;
  }
  const style = getComputedStyle(document.documentElement);
  for (const name of HOST_CSS_VARS) {
    const val = style.getPropertyValue(name).trim();
    if (val) vars[name] = val;
  }
  return vars;
}

export function buildHostContextSnapshot(
  state: TimelineState,
  reason: HostContextReason,
  locale = getLocale(),
  themeKind = typeof document !== "undefined"
    ? (document.documentElement.dataset.theme ?? "dark")
    : "dark",
  cssVars: Record<string, string> = readHostThemeCssVars(),
): HostContextSnapshot {
  const span = spanSeconds(state.division);
  const t1Sec = state.viewEnd;
  const t0Sec = t1Sec - span;
  const series = state.series
    .filter(
      (s) =>
        s.actualMode !== "none" && (s.seriesId >= 0 || state.streamBuffer.hasTrace(s.seriesId)),
    )
    .map((s) => ({
      seriesId: s.seriesId,
      name: s.name,
      color: colorOf(state, s),
      actualMode: s.actualMode,
    }));
  return {
    type: "haltd:context",
    locale,
    themeKind,
    canvasTheme: state.canvasTheme,
    cssVars,
    series,
    selectedSeriesId: state.selectedSeriesId,
    viewRange: { t0Sec, t1Sec },
    cursors: {
      sSec: state.sampleCursor,
      aSec: state.cursorA,
      bSec: state.cursorB,
    },
    reason,
  };
}

// Use the same daemon FFT as the live path. Never register an offline
// recomputation as a live series or publish its samples to subscribers.
export async function offlineSpectrum(
  client: Client,
  params: Record<string, unknown>,
  buffer?: TimelineState["streamBuffer"],
): Promise<SpectrumResult> {
  const id = Number(params.seriesId);
  const t0 = Number(params.t0);
  const t1 = Number(params.t1);
  if (!buffer?.hasTrace(id)) throw new Error("Offline waveform is no longer mounted");
  const win = buffer.getWindow(id, t0 / 1e9, t1 / 1e9);
  if (!win) throw new Error("No offline samples in the selected range");
  const offlineSamples: [number, number][] = [];
  for (let i = win.start; i < win.end; i++) {
    const t = Math.round(win.ts[i] * 1e9);
    if (t < t0 || t >= t1) continue;
    if (offlineSamples.length === 65536)
      throw new Error("Narrow the offline FFT window to 65536 samples");
    if (!Number.isFinite(win.vs[i]))
      throw new Error("Offline FFT window contains missing or invalid data");
    offlineSamples.push([t, win.vs[i]]);
  }
  const result = await client.call<SpectrumResult>("analysis.spectrum", {
    ...params,
    seriesId: 0,
    offlineSamples,
  });
  return { ...result, seriesId: id };
}

/**
 * Attach the canonical bidirectional `postMessage` bridge to a sandboxed plugin iframe.
 * Returns a cleanup callback to remove the window listener when the iframe unmounts.
 */
export function attachPluginIframeBridge(
  iframe: HTMLIFrameElement,
  panel: PluginUiEntry,
  client: Client,
  getContext: (reason: HostContextReason) => HostContextSnapshot,
  actions?: PluginHostActions,
  buffer?: TimelineState["streamBuffer"],
): () => void {
  const onMessage = async (event: MessageEvent) => {
    if (event.source !== iframe.contentWindow) return;
    const msg = event.data as Record<string, unknown> | null;
    if (!msg || typeof msg !== "object") return;

    if (msg.type === "haltd:ready") {
      iframe.contentWindow?.postMessage(getContext("init"), "*");
      return;
    }

    if (msg.type === "haltd:action" && actions) {
      if (
        msg.action === "jumpToTime" &&
        typeof msg.tSec === "number" &&
        Number.isFinite(msg.tSec)
      ) {
        actions.jumpToTime(msg.tSec);
      } else if (
        msg.action === "focusSpan" &&
        typeof msg.startSec === "number" &&
        typeof msg.endSec === "number" &&
        Number.isFinite(msg.startSec) &&
        Number.isFinite(msg.endSec)
      ) {
        actions.focusSpan(msg.startSec, msg.endSec);
      }
      return;
    }

    if (typeof msg.method !== "string") return;
    if (!isPluginRpcAllowed(msg.method, panel.allowedRpcs)) {
      iframe.contentWindow?.postMessage(
        { id: msg.id, error: `RPC ${msg.method} is not declared in plugin manifest` },
        "*",
      );
      return;
    }
    try {
      const rawParams =
        msg.params && typeof msg.params === "object" ? (msg.params as Record<string, unknown>) : {};
      const { _pluginToken: _ignoredToken, ...cleanParams } = rawParams;
      const scopedParams: Record<string, unknown> = { ...cleanParams, _uiPluginId: panel.id };
      const result =
        msg.method === "analysis.spectrum" && Number(scopedParams.seriesId) < 0
          ? await offlineSpectrum(client, scopedParams, buffer)
          : await client.call(msg.method, scopedParams);
      iframe.contentWindow?.postMessage({ id: msg.id, result }, "*");
    } catch (err) {
      iframe.contentWindow?.postMessage(
        { id: msg.id, error: err instanceof Error ? err.message : String(err) },
        "*",
      );
    }
  };
  window.addEventListener("message", onMessage);
  return () => window.removeEventListener("message", onMessage);
}

interface MountedDrawerPlugin {
  entry: PluginUiEntry;
  iframe: HTMLIFrameElement;
  dispose: () => void;
}

/**
 * Manages `slot: "drawer"` sandboxed plugin tabs docked directly inside the main
 * Timeline bottom inspector drawer (including the canonical built-in FFT plugin).
 */
export class PluginDrawerHost {
  private entries: PluginUiEntry[] = [];
  private activePluginId: string | null = null;
  private mounted = new Map<string, MountedDrawerPlugin>();
  private lastLivePushMs = 0;

  private readonly tabsHost = document.getElementById("plugin-drawer-tabs");
  private readonly paneHost = document.getElementById("drawer-plugin-host");

  constructor(
    private readonly client: Client,
    private readonly state: TimelineState,
    private readonly actions: PluginHostActions,
    private readonly onSelectDrawerTab: (pluginId: string) => void,
    private readonly onCloseIfRemoved: (pluginId: string) => void,
  ) {}

  get activeId(): string | null {
    return this.activePluginId;
  }

  getDrawerEntries(): readonly PluginUiEntry[] {
    return this.entries;
  }

  syncPanels(allPanels: readonly PluginUiEntry[]): void {
    const drawerPanels = allPanels.filter((p) => p.slot === "drawer");
    const sig = drawerPanels
      .map((p) => `${p.id}|${p.title}|${p.uiUrl}|${p.allowedRpcs.join(",")}`)
      .join(";");
    const prevSig = this.entries
      .map((p) => `${p.id}|${p.title}|${p.uiUrl}|${p.allowedRpcs.join(",")}`)
      .join(";");
    if (sig === prevSig) return;

    this.entries = drawerPanels;
    const byId = new Map(drawerPanels.map((p) => [p.id, p]));
    for (const [id, m] of this.mounted) {
      const next = byId.get(id);
      if (
        !next ||
        next.uiUrl !== m.entry.uiUrl ||
        next.allowedRpcs.join(",") !== m.entry.allowedRpcs.join(",")
      ) {
        m.dispose();
        m.iframe.remove();
        this.mounted.delete(id);
        if (this.activePluginId === id) {
          this.activePluginId = null;
          this.onCloseIfRemoved(id);
        }
      }
    }
    this.renderTabs();
  }

  refreshLocale(): void {
    this.renderTabs();
  }

  private localizedTitle(entry: PluginUiEntry): string {
    if (entry.id === "haltd.builtin.fft") {
      return t("tl.axis.fft");
    }
    return entry.title;
  }

  private renderTabs(): void {
    if (!this.tabsHost) return;
    this.tabsHost.replaceChildren();
    for (const entry of this.entries) {
      const btn = document.createElement("button");
      btn.type = "button";
      btn.className = "mini-btn plugin-drawer-tab";
      btn.dataset.pluginTab = entry.id;
      const label = this.localizedTitle(entry);
      btn.textContent = label;
      btn.title =
        entry.id === "haltd.builtin.fft" ? t("tl.axis.fftTitle") : `${label} (${entry.id})`;
      btn.setAttribute("aria-pressed", String(this.activePluginId === entry.id));
      btn.addEventListener("click", () => this.onSelectDrawerTab(entry.id));
      this.tabsHost.append(btn);
    }
  }

  setActivePlugin(pluginId: string | null): void {
    this.activePluginId = pluginId;
    if (this.tabsHost) {
      for (const btn of this.tabsHost.querySelectorAll<HTMLButtonElement>("[data-plugin-tab]")) {
        btn.setAttribute("aria-pressed", String(btn.dataset.pluginTab === pluginId));
      }
    }
    if (!this.paneHost) return;

    for (const [id, m] of this.mounted) {
      m.iframe.hidden = id !== pluginId;
    }
    if (!pluginId) {
      this.paneHost.hidden = true;
      return;
    }

    const entry = this.entries.find((p) => p.id === pluginId);
    if (!entry) {
      this.paneHost.hidden = true;
      return;
    }

    this.paneHost.hidden = false;
    let mounted = this.mounted.get(pluginId);
    if (!mounted) {
      const iframe = document.createElement("iframe");
      iframe.setAttribute("sandbox", "allow-scripts");
      iframe.className = "plugin-drawer-iframe";
      iframe.title = entry.title;
      iframe.src = entry.uiUrl;
      this.paneHost.append(iframe);
      const dispose = attachPluginIframeBridge(
        iframe,
        entry,
        this.client,
        (reason) => buildHostContextSnapshot(this.state, reason),
        this.actions,
        this.state.streamBuffer,
      );
      mounted = { entry, iframe, dispose };
      this.mounted.set(pluginId, mounted);
    } else {
      mounted.iframe.hidden = false;
      this.pushContext(mounted, "view");
    }
  }

  notifyContext(reason: HostContextReason): void {
    if (!this.activePluginId) return;
    if (reason === "live") {
      const now = performance.now();
      if (now - this.lastLivePushMs < LIVE_TICK_MIN_INTERVAL_MS) return;
      this.lastLivePushMs = now;
    }
    const mounted = this.mounted.get(this.activePluginId);
    if (mounted) {
      this.pushContext(mounted, reason);
    }
  }

  private pushContext(mounted: MountedDrawerPlugin, reason: HostContextReason): void {
    mounted.iframe.contentWindow?.postMessage(buildHostContextSnapshot(this.state, reason), "*");
  }
}
