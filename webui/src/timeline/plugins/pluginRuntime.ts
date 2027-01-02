/**
 * Runtime coordinator for discovered plugins, live derived overlays,
 * sandboxed iframe command dispatch, and trusted ES-module / CSS extensions.
 */

import { buildLiveDerivedOverlay, type LiveOverlayPayload } from "../derivedView";
import { saveExportViaHostOrBrowser } from "../exportCsv";
import { PluginExtensionLoader } from "../extensions/loader";
import { captureTimeline } from "../extensions/plotCapture";
import { statusMessage } from "../planDraft";
import type { TimelineStore } from "../store";
import { buildHostContextSnapshot, type HostContextReason, type PluginHostActions } from "./bridge";
import { isPluginUiEnabled } from "./localUiState";
import type { PluginUiEntry, PluginUiSlot } from "./permissions";

export const BUILTIN_FFT_PLUGIN_ID = "haltd.builtin.fft";
const PLUGIN_LIVE_MIN_MS = 250;

export class PluginRuntimeCoordinator {
  readonly extensionLoader: PluginExtensionLoader;
  readonly hostActions: PluginHostActions;

  private lastLiveOverlayRev = -1;
  private lastExternalSeriesRev = -1;
  private pollingOverlays = false;
  private lastPluginLiveMs = 0;
  private readonly iframes = new Map<string, HTMLIFrameElement>();
  private readonly pendingCmds = new Map<
    string,
    Array<{ commandId: string; payload?: Record<string, unknown> }>
  >();

  constructor(private readonly store: TimelineStore) {
    const setCursors = (a: number | null, b: number | null) => {
      store.state.cursorA = a;
      store.state.cursorB = b;
      store.queryCtrl.scheduler.invalidate("readouts", "inspector", "overlays");
    };
    const selectSeries = (id: number) => {
      const m = store.state.series.find((s) => s.seriesId === id);
      if (m) store.seriesActions.selectSignal(m, m.group ?? "default");
    };
    const base = {
      jumpToTime: (tSec: number) => store.jumpToTime(tSec),
      focusSpan: (s: number, e: number) =>
        store.seriesActions.interactionCallbacks.onFocusSpan(s, e),
      setCursors,
      selectSeries,
      openDrawer: (tabId: string) => store.openDrawer(tabId),
      setStatusNotice: (text: string) => statusMessage(text),
    };
    this.hostActions = {
      ...base,
      onContribute: (pluginId, title, payload) =>
        store.registry.applySandboxedContribution(pluginId, title, payload, (id, cmd, data, open) =>
          this.dispatchCommand(id, cmd, data, open),
        ),
    };
    this.extensionLoader = new PluginExtensionLoader(store.client, store.state, store.registry, {
      ...base,
      getContext: () => buildHostContextSnapshot(store.state, "view"),
      openSurface: (id) => store.openAnySurface(id),
      capturePlot: (kind, trackName) =>
        kind === "fft" ? (store.captureSpectrum?.() ?? null) : captureTimeline(store, trackName),
      saveImage: (blob, filename) => {
        const kind = blob.type === "image/png" ? "png" : blob.type === "image/gif" ? "gif" : null;
        if (blob.size > 8 * 1024 * 1024) {
          return Promise.resolve({ ok: false, message: "Image exceeds the 8 MiB export limit" });
        }
        return kind
          ? saveExportViaHostOrBrowser({ kind, defaultFilename: filename, blob })
          : Promise.resolve({ ok: false, message: "Unsupported image format" });
      },
    });
  }

  resetPollRevisions(): void {
    this.lastLiveOverlayRev = -1;
    this.lastExternalSeriesRev = -1;
  }

  registerIframe(pluginId: string, iframe: HTMLIFrameElement | null): void {
    if (!iframe) return void this.iframes.delete(pluginId);
    this.iframes.set(pluginId, iframe);
    const queued = this.pendingCmds.get(pluginId);
    if (queued?.length) {
      this.pendingCmds.delete(pluginId);
      window.setTimeout(() => {
        for (const item of queued) {
          iframe.contentWindow?.postMessage(
            { type: "haltd:command", commandId: item.commandId, payload: item.payload },
            "*",
          );
        }
      }, 60);
    }
  }

  dispatchCommand(
    pluginId: string,
    commandId: string,
    payload?: Record<string, unknown>,
    openPlugin = false,
  ): void {
    if (openPlugin) {
      const panel = this.store.pluginPanels.peek().find((p) => p.id === pluginId);
      if (panel?.slot === "drawer") this.store.openDrawer(`plugin:${pluginId}`);
      else if (panel?.slot === "panel") this.store.openAnySurface(`plugin:${pluginId}`);
      else if (panel) this.store.pluginDialog.value = panel;
    }
    const iframe = this.iframes.get(pluginId);
    if (iframe?.contentWindow) {
      iframe.contentWindow.postMessage({ type: "haltd:command", commandId, payload }, "*");
      return;
    }
    const queue = this.pendingCmds.get(pluginId) ?? [];
    queue.push({ commandId, payload });
    this.pendingCmds.set(pluginId, queue.slice(-8));
  }

  notifyIframes(reason: HostContextReason): void {
    if (reason === "live") {
      const now = performance.now();
      if (now - this.lastPluginLiveMs < PLUGIN_LIVE_MIN_MS) return;
      this.lastPluginLiveMs = now;
    }
    if (this.iframes.size === 0) return;
    const snap = buildHostContextSnapshot(this.store.state, reason);
    for (const iframe of this.iframes.values()) iframe.contentWindow?.postMessage(snap, "*");
  }

  async pollLiveDerivedOverlays(): Promise<void> {
    const { client, state } = this.store;
    if (client.channel !== "v2" || this.pollingOverlays) return;
    this.pollingOverlays = true;
    try {
      const res = await client.call<{
        revision: number;
        seriesRevision: number;
        originNs: number;
        overlays: LiveOverlayPayload[];
      }>("source.derivedOverlays");
      if (res.seriesRevision !== this.lastExternalSeriesRev) {
        await this.store.queryCtrl.loadSeries();
        this.lastExternalSeriesRev = res.seriesRevision;
      }
      if (state.derivedOverlay?.source === "offline") {
        this.lastLiveOverlayRev = -1;
        return;
      }
      if (res.revision !== this.lastLiveOverlayRev) {
        this.lastLiveOverlayRev = res.revision;
        const prevTent =
          state.derivedOverlay?.source === "live" ? state.derivedOverlay.tentative : null;
        const merged = buildLiveDerivedOverlay(res.overlays ?? [], res.originNs ?? 0);
        if (merged || state.derivedOverlay?.source === "live") {
          state.derivedOverlay = merged;
          if (prevTent !== (merged?.tentative ?? null)) this.store.rebuild();
          this.store.bumpDerived();
          this.store.bumpUi();
          this.store.queryCtrl.scheduler.invalidate("overlays");
        }
      }
    } catch {
      // Optional
    } finally {
      this.pollingOverlays = false;
    }
  }

  async pollPluginUiPanels(): Promise<void> {
    const { client, state } = this.store;
    if (client.channel !== "v2") return;
    try {
      const res = await client.call<{
        plugins: {
          id: string;
          role?: string;
          enabled?: boolean;
          trustDigest?: string;
          uiTitle?: string | null;
          uiUrl?: string | null;
          uiSlot?: PluginUiSlot | null;
          uiAllowedRpcs?: string[];
          uiExtensionUrl?: string | null;
          uiStyleUrls?: string[];
        }[];
      }>("plugin.list", state.workspace ? { workspace: state.workspace } : {});

      const decoding = res.plugins?.some((p) => p.role === "decoder" && p.enabled) ?? false;
      this.store.decoderEnabled.value = decoding;
      if (!decoding && this.store.activeDrawer.peek() === "disassembly") this.store.closeDrawer();
      const allEntries: PluginUiEntry[] = (res.plugins ?? [])
        .filter(
          (p) =>
            isPluginUiEnabled(p.id) &&
            Boolean(p.uiUrl || p.uiExtensionUrl || (p.uiStyleUrls?.length ?? 0) > 0),
        )
        .map((p) => ({
          id: p.id,
          title: p.uiTitle || p.id,
          uiUrl: p.uiUrl ?? "",
          slot: p.uiSlot ?? "dialog",
          allowedRpcs: p.uiAllowedRpcs ?? [],
          extensionUrl: p.uiExtensionUrl ?? null,
          styleUrls: p.uiStyleUrls ?? [],
          trustDigest: p.trustDigest,
        }));

      this.extensionLoader.sync(allEntries);
      const fftOn = allEntries.some((p) => p.id === BUILTIN_FFT_PLUGIN_ID && Boolean(p.uiUrl));
      this.store.fftEnabled.value = fftOn;
      if (!fftOn && this.store.activeDrawer.peek() === "fft") this.store.closeDrawer();

      const external = allEntries.filter((p) => p.id !== BUILTIN_FFT_PLUGIN_ID && Boolean(p.uiUrl));
      const nextIds = new Set(external.map((p) => p.id));
      for (const old of this.store.pluginPanels.peek()) {
        if (!nextIds.has(old.id)) {
          this.store.registry.clearPlugin(old.id);
          if (this.store.activeDrawer.peek() === `plugin:${old.id}`) this.store.closeDrawer();
          if (this.store.activePluginSurface.peek() === `plugin:${old.id}`) {
            this.store.activePluginSurface.value = null;
          }
        }
      }
      this.store.pluginPanels.value = external;
      this.store.bumpUi();
    } catch {
      // Optional
    }
  }

  dispose(): void {
    this.extensionLoader.disposeAll();
  }
}
