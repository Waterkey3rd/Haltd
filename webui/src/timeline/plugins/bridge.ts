/**
 * Sandboxed iframe `postMessage` bridge, host context snapshot, shared plugin
 * RPC dispatcher, and offline FFT adapter.
 */

import type { Client, SpectrumResult } from "../../client";
import { getLocale } from "../../i18n";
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

const VIEW_SCOPED_RPCS = new Set([
  "analysis.spectrum",
  "timeline.query",
  "timeline.stats",
  "timeline.search",
  "events.query",
]);

export function readHostThemeCssVars(): Record<string, string> {
  const vars: Record<string, string> = {};
  if (typeof document === "undefined" || typeof getComputedStyle !== "function") return vars;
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
  const t1Sec = state.viewEnd;
  const t0Sec = t1Sec - spanSeconds(state.division);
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
    cursors: { sSec: state.sampleCursor, aSec: state.cursorA, bSec: state.cursorB },
    reason,
  };
}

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

/** Shared allowlist + `_uiPluginId` + offline-view scoping RPC call for iframe & ES-module plugins. */
export async function callPluginRpc<T = unknown>(
  client: Client,
  pluginId: string,
  allowedRpcs: readonly string[],
  method: string,
  rawParams: Record<string, unknown> = {},
  offlineViewId?: number,
  buffer?: TimelineState["streamBuffer"],
): Promise<T> {
  if (!isPluginRpcAllowed(method, allowedRpcs)) {
    throw new Error(`RPC ${method} is not declared in plugin manifest`);
  }
  const { _pluginToken: _ignored, ...clean } = rawParams;
  const scoped: Record<string, unknown> = {
    ...clean,
    ...(offlineViewId !== undefined && VIEW_SCOPED_RPCS.has(method) && clean.viewId === undefined
      ? { viewId: offlineViewId }
      : {}),
    _uiPluginId: pluginId,
  };
  const sid = Number(scoped.seriesId);
  if (method === "analysis.spectrum" && Number.isFinite(sid) && buffer?.hasTrace(sid)) {
    return (await offlineSpectrum(client, scoped, buffer)) as T;
  }
  return client.call<T>(method, scoped);
}

const isFin = (v: unknown): v is number => typeof v === "number" && Number.isFinite(v);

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
      if (msg.action === "jumpToTime" && isFin(msg.tSec)) actions.jumpToTime(msg.tSec);
      else if (msg.action === "focusSpan" && isFin(msg.startSec) && isFin(msg.endSec)) {
        actions.focusSpan(msg.startSec, msg.endSec);
      } else if (msg.action === "setCursors") {
        actions.setCursors?.(isFin(msg.aSec) ? msg.aSec : null, isFin(msg.bSec) ? msg.bSec : null);
      } else if (msg.action === "selectSeries" && isFin(msg.seriesId)) {
        actions.selectSeries?.(msg.seriesId);
      } else if (msg.action === "openDrawer" && typeof msg.tabId === "string") {
        actions.openDrawer?.(msg.tabId);
      } else if (msg.action === "setStatusNotice" && typeof msg.text === "string") {
        actions.setStatusNotice?.(msg.text.slice(0, 160));
      }
      return;
    }
    if (typeof msg.method !== "string") return;
    try {
      const raw =
        msg.params && typeof msg.params === "object" ? (msg.params as Record<string, unknown>) : {};
      const result = await callPluginRpc(
        client,
        panel.id,
        panel.allowedRpcs,
        msg.method,
        raw,
        getOfflineViewId?.(),
        buffer,
      );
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
