/**
 * Lifecycle manager for `slot: "drawer"` sandboxed plugin iframes docked inside
 * the Timeline bottom inspector drawer.
 */

import type { Client } from "../../client";
import { t } from "../../i18n";
import type { TimelineState } from "../state";
import {
  attachPluginIframeBridge,
  buildHostContextSnapshot,
  type HostContextReason,
  type PluginHostActions,
} from "./bridge";
import type { PluginUiEntry } from "./permissions";

const LIVE_TICK_MIN_INTERVAL_MS = 250;

interface MountedDrawerPlugin {
  entry: PluginUiEntry;
  iframe: HTMLIFrameElement;
  dispose: () => void;
}

export class PluginDrawerHost {
  private entries: PluginUiEntry[] = [];
  private activePluginId: string | null = null;
  private mounted = new Map<string, MountedDrawerPlugin>();
  private lastLivePushMs = 0;

  private readonly tabsHost: HTMLElement | null;
  private readonly paneHost: HTMLElement | null;

  constructor(
    private readonly client: Client,
    private readonly state: TimelineState,
    private readonly actions: PluginHostActions,
    private readonly onSelectDrawerTab: (pluginId: string) => void,
    private readonly onCloseIfRemoved: (pluginId: string) => void,
    tabsHost: HTMLElement | null = typeof document !== "undefined"
      ? document.getElementById("plugin-drawer-tabs")
      : null,
    paneHost: HTMLElement | null = typeof document !== "undefined"
      ? document.getElementById("drawer-plugin-host")
      : null,
  ) {
    this.tabsHost = tabsHost;
    this.paneHost = paneHost;
  }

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
      } else if (next.title !== m.entry.title) {
        m.entry = next;
        m.iframe.title = next.title;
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
        () => this.state.offlineView?.viewId,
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
