/**
 * Runtime coordinator for discovered plugins, live derived overlays,
 * sandboxed iframe command dispatch, and trusted ES-module / CSS extensions.
 */

import type { Client } from "../../client";
import { buildLiveDerivedOverlay, type LiveOverlayPayload } from "../derivedView";
import { PluginExtensionLoader } from "../extensions/loader";
import type { UiExtensionRegistry } from "../extensions/registry";
import { statusMessage } from "../planDraft";
import type { TimelineState } from "../state";
import { buildHostContextSnapshot, type HostContextReason, type PluginHostActions } from "./bridge";
import type { PluginUiEntry, PluginUiSlot } from "./permissions";

export const BUILTIN_FFT_PLUGIN_ID = "haltd.builtin.fft";
const PLUGIN_LIVE_MIN_MS = 250;

export interface PluginRuntimeHost {
  readonly client: Client;
  readonly state: TimelineState;
  readonly registry: UiExtensionRegistry;
  jumpToTime(tSec: number): void;
  focusSpan(startSec: number, endSec: number): void;
  setCursors(aSec: number | null, bSec: number | null): void;
  selectSeries(seriesId: number): void;
  openDrawer(tabId: string): void;
  closeDrawer(): void;
  activeDrawer(): string | null;
  openSurface(surfaceId: string): void;
  activePluginSurface(): string | null;
  clearPluginSurface(): void;
  openPluginDialog(panel: PluginUiEntry): void;
  onFftEnabledChanged(enabled: boolean): void;
  onPluginPanelsChanged(panels: readonly PluginUiEntry[]): void;
  getPluginPanels(): readonly PluginUiEntry[];
  loadSeries(): Promise<void>;
  rebuild(): void;
  invalidateOverlays(): void;
  bumpDerived(): void;
  bumpUi(): void;
}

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

  constructor(private readonly host: PluginRuntimeHost) {
    this.hostActions = {
      jumpToTime: (tSec) => host.jumpToTime(tSec),
      focusSpan: (s, e) => host.focusSpan(s, e),
      setCursors: (a, b) => host.setCursors(a, b),
      selectSeries: (id) => host.selectSeries(id),
      openDrawer: (tabId) => host.openDrawer(tabId),
      setStatusNotice: (text) => statusMessage(text),
      onContribute: (pluginId, title, payload) => {
        host.registry.applySandboxedContribution(pluginId, title, payload, (id, cmd, data, open) =>
          this.dispatchCommand(id, cmd, data, open),
        );
      },
    };

    this.extensionLoader = new PluginExtensionLoader(host.client, host.state, host.registry, {
      getContext: () => buildHostContextSnapshot(host.state, "view"),
      jumpToTime: (tSec) => host.jumpToTime(tSec),
      focusSpan: (s, e) => host.focusSpan(s, e),
      setCursors: (a, b) => host.setCursors(a, b),
      selectSeries: (id) => host.selectSeries(id),
      openDrawer: (tabId) => host.openDrawer(tabId),
      openSurface: (id) => host.openSurface(id),
      setStatusNotice: (text) => statusMessage(text),
    });
  }

  resetPollRevisions(): void {
    this.lastLiveOverlayRev = -1;
    this.lastExternalSeriesRev = -1;
  }

  registerIframe(pluginId: string, iframe: HTMLIFrameElement | null): void {
    if (!iframe) {
      this.iframes.delete(pluginId);
      return;
    }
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
      const panel = this.host.getPluginPanels().find((p) => p.id === pluginId);
      if (panel?.slot === "drawer") this.host.openDrawer(`plugin:${pluginId}`);
      else if (panel?.slot === "panel") this.host.openSurface(`plugin:${pluginId}`);
      else if (panel) this.host.openPluginDialog(panel);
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
    const snap = buildHostContextSnapshot(this.host.state, reason);
    for (const iframe of this.iframes.values()) {
      iframe.contentWindow?.postMessage(snap, "*");
    }
  }

  async pollLiveDerivedOverlays(): Promise<void> {
    if (this.host.client.channel !== "v2" || this.pollingOverlays) return;
    this.pollingOverlays = true;
    try {
      const res = await this.host.client.call<{
        revision: number;
        seriesRevision: number;
        originNs: number;
        overlays: LiveOverlayPayload[];
      }>("source.derivedOverlays");
      if (res.seriesRevision !== this.lastExternalSeriesRev) {
        await this.host.loadSeries();
        this.lastExternalSeriesRev = res.seriesRevision;
      }
      if (this.host.state.derivedOverlay?.source === "offline") {
        this.lastLiveOverlayRev = -1;
        return;
      }
      if (res.revision !== this.lastLiveOverlayRev) {
        this.lastLiveOverlayRev = res.revision;
        const prevTent =
          this.host.state.derivedOverlay?.source === "live"
            ? this.host.state.derivedOverlay.tentative
            : null;
        const merged = buildLiveDerivedOverlay(res.overlays ?? [], res.originNs ?? 0);
        if (merged || this.host.state.derivedOverlay?.source === "live") {
          this.host.state.derivedOverlay = merged;
          if (prevTent !== (merged?.tentative ?? null)) this.host.rebuild();
          this.host.bumpDerived();
          this.host.bumpUi();
          this.host.invalidateOverlays();
        }
      }
    } catch {
      // Optional
    } finally {
      this.pollingOverlays = false;
    }
  }

  async pollPluginUiPanels(): Promise<void> {
    if (this.host.client.channel !== "v2") return;
    try {
      const res = await this.host.client.call<{
        plugins: {
          id: string;
          trustDigest?: string;
          uiTitle?: string | null;
          uiUrl?: string | null;
          uiSlot?: PluginUiSlot | null;
          uiAllowedRpcs?: string[];
          uiExtensionUrl?: string | null;
          uiStyleUrls?: string[];
        }[];
      }>("plugin.list", this.host.state.workspace ? { workspace: this.host.state.workspace } : {});

      const allEntries: PluginUiEntry[] = (res.plugins ?? [])
        .filter((p) => Boolean(p.uiUrl || p.uiExtensionUrl || (p.uiStyleUrls?.length ?? 0) > 0))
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
      this.host.onFftEnabledChanged(fftOn);
      if (!fftOn && this.host.activeDrawer() === "fft") this.host.closeDrawer();

      const external = allEntries.filter((p) => p.id !== BUILTIN_FFT_PLUGIN_ID && Boolean(p.uiUrl));
      const prevIds = new Set(this.host.getPluginPanels().map((p) => p.id));
      const nextIds = new Set(external.map((p) => p.id));
      for (const oldId of prevIds) {
        if (!nextIds.has(oldId)) {
          this.host.registry.clearPlugin(oldId);
          if (this.host.activeDrawer() === `plugin:${oldId}`) this.host.closeDrawer();
          if (this.host.activePluginSurface() === `plugin:${oldId}`) this.host.clearPluginSurface();
        }
      }
      this.host.onPluginPanelsChanged(external);
      this.host.bumpUi();
    } catch {
      // Optional
    }
  }

  dispose(): void {
    this.extensionLoader.disposeAll();
  }
}
