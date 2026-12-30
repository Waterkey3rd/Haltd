/**
 * Sandboxed iframe `postMessage` bridge, host theme/context snapshot, offline FFT
 * adapter, and modal plugin dialog launcher.
 */

import type { Client, SpectrumResult } from "../../client";
import { getLocale, t } from "../../i18n";
import type { CanvasTheme } from "../../theme";
import { spanSeconds } from "../math";
import { isOfflineDerivedSeries, isQueryableServerSeries } from "../seriesSource";
import { colorOf, type TimelineState } from "../state";
import { isPluginRpcAllowed, type PluginUiEntry } from "./permissions";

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
  setCursors?(aSec: number | null, bSec: number | null): void;
  selectSeries?(seriesId: number): void;
  openDrawer?(tabId: string): void;
  setStatusNotice?(text: string): void;
  onContribute?(pluginId: string, pluginTitle: string, payload: unknown): void;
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
        isQueryableServerSeries(s) ||
        (isOfflineDerivedSeries(s) && state.streamBuffer.hasTrace(s.seriesId)),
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
  getOfflineViewId?: () => number | undefined,
): () => void {
  const onMessage = async (event: MessageEvent) => {
    if (event.source !== iframe.contentWindow) return;
    const msg = event.data as Record<string, unknown> | null;
    if (!msg || typeof msg !== "object") return;

    if (msg.type === "haltd:ready") {
      iframe.contentWindow?.postMessage(getContext("init"), "*");
      return;
    }

    if (msg.type === "haltd:contribute") {
      actions?.onContribute?.(panel.id, panel.title, msg);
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
      } else if (msg.action === "setCursors" && actions.setCursors) {
        const aSec = typeof msg.aSec === "number" && Number.isFinite(msg.aSec) ? msg.aSec : null;
        const bSec = typeof msg.bSec === "number" && Number.isFinite(msg.bSec) ? msg.bSec : null;
        actions.setCursors(aSec, bSec);
      } else if (
        msg.action === "selectSeries" &&
        typeof msg.seriesId === "number" &&
        Number.isFinite(msg.seriesId)
      ) {
        actions.selectSeries?.(msg.seriesId);
      } else if (msg.action === "openDrawer" && typeof msg.tabId === "string") {
        actions.openDrawer?.(msg.tabId);
      } else if (msg.action === "setStatusNotice" && typeof msg.text === "string") {
        actions.setStatusNotice?.(msg.text.slice(0, 160));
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
      const offlineViewId = getOfflineViewId?.();
      const viewScoped =
        offlineViewId !== undefined &&
        (msg.method === "analysis.spectrum" ||
          msg.method === "timeline.query" ||
          msg.method === "timeline.stats" ||
          msg.method === "timeline.search" ||
          msg.method === "events.query");
      const scopedParams: Record<string, unknown> = {
        ...cleanParams,
        ...(viewScoped && cleanParams.viewId === undefined ? { viewId: offlineViewId } : {}),
        _uiPluginId: panel.id,
      };
      const seriesId = Number(scopedParams.seriesId);
      const result =
        msg.method === "analysis.spectrum" &&
        Number.isFinite(seriesId) &&
        buffer?.hasTrace(seriesId)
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

/**
 * Open a restricted `<iframe sandbox="allow-scripts">` modal dialog sharing the
 * canonical `attachPluginIframeBridge` RPC & host-context bridge.
 */
export function openSandboxedPluginDialog(
  client: Client,
  state: TimelineState,
  panel: PluginUiEntry,
  actions?: PluginHostActions,
): void {
  const dialog = document.createElement("dialog");
  dialog.className = "run-analysis plugin-iframe-dialog";
  const header = document.createElement("header");
  const title = document.createElement("h2");
  title.textContent = panel.title;
  const closeBtn = document.createElement("button");
  closeBtn.type = "button";
  closeBtn.textContent = t("common.close");
  closeBtn.onclick = () => dialog.close();
  header.append(title, closeBtn);

  const iframe = document.createElement("iframe");
  iframe.setAttribute("sandbox", "allow-scripts");
  iframe.src = panel.uiUrl;
  iframe.style.width = "100%";
  iframe.style.height = "65vh";
  iframe.style.border = "0";
  dialog.append(header, iframe);

  const dispose = attachPluginIframeBridge(
    iframe,
    panel,
    client,
    (reason) => buildHostContextSnapshot(state, reason),
    actions,
    state.streamBuffer,
    () => state.offlineView?.viewId,
  );
  dialog.onclose = () => {
    dispose();
    dialog.remove();
  };
  document.body.append(dialog);
  dialog.showModal();
}
