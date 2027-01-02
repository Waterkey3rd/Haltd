/**
 * Hot-loadable runtime for trusted frontend plugin stylesheets (`ui.styles`)
 * and ES Module extensions (`ui.extension`).
 */

import { signal } from "@preact/signals";
import { Fragment, h } from "preact";
import * as hooks from "preact/hooks";
import type { Client } from "../../client";
import type { CanvasTheme } from "../../theme";
import type { SaveExportResult } from "../exportCsv";
import {
  buildHostContextSnapshot,
  callPluginRpc,
  type HostContextSnapshot,
} from "../plugins/bridge";
import type { PluginUiEntry } from "../plugins/permissions";
import type { TimelineState } from "../state";
import type { PlotCapture } from "./plotCapture";
import type { UiExtension, UiExtensionRegistry } from "./registry";

export interface PluginUiHostFacade {
  getContext(): HostContextSnapshot;
  jumpToTime(tSec: number): void;
  focusSpan(startSec: number, endSec: number): void;
  setCursors(aSec: number | null, bSec: number | null): void;
  selectSeries(seriesId: number): void;
  openDrawer(tabId: string): void;
  openSurface(surfaceId: string): void;
  setStatusNotice(text: string): void;
  capturePlot?(kind: "timeline" | "fft", trackName?: string): PlotCapture | null;
  saveImage?(blob: Blob, filename: string): Promise<SaveExportResult>;
}

export interface HaltdPluginModuleContext {
  readonly pluginId: string;
  readonly preact: {
    readonly h: typeof h;
    readonly Fragment: typeof Fragment;
    readonly hooks: typeof hooks;
    readonly signal: typeof signal;
  };
  registerExtension(ext: Omit<UiExtension, "pluginId">): () => void;
  readonly theme: {
    setCssVars(vars: Record<string, string | null>): void;
    setCanvasThemePatch(patch: Partial<CanvasTheme> | null): void;
    reset(): void;
  };
  readonly ui: PluginUiHostFacade;
  rpc<T = unknown>(method: string, params?: Record<string, unknown>): Promise<T>;
}

export interface PluginExtensionModule {
  activate?(
    ctx: HaltdPluginModuleContext,
  ): undefined | void | (() => void) | Promise<undefined | (() => void)>;
  deactivate?(): void | Promise<void>;
}

interface LoadedExtension {
  readonly sig: string;
  readonly cssKeys: Set<string>;
  disposeFn?: () => void;
  module?: PluginExtensionModule;
}

export type ModuleImporter = (url: string) => Promise<PluginExtensionModule>;
const defaultImporter: ModuleImporter = (url) =>
  import(/* @vite-ignore */ url) as Promise<PluginExtensionModule>;

const verQuery = (d?: string) => (d ? `?v=${encodeURIComponent(d)}` : "");
const styleSig = (e?: PluginUiEntry) =>
  e?.styleUrls?.length ? `${e.trustDigest ?? ""}|${e.styleUrls.join(",")}` : "";
const moduleSig = (e?: PluginUiEntry) =>
  e?.extensionUrl ? `${e.trustDigest ?? ""}|${e.extensionUrl}|${e.allowedRpcs.join(",")}` : "";

export class PluginExtensionLoader {
  private readonly loadedStyles = new Map<string, { sig: string; links: HTMLLinkElement[] }>();
  private readonly loadedModules = new Map<string, LoadedExtension>();

  constructor(
    private readonly client: Client,
    private readonly state: TimelineState,
    private readonly registry: UiExtensionRegistry,
    private readonly ui: PluginUiHostFacade,
    private readonly importer: ModuleImporter = defaultImporter,
  ) {}

  sync(entries: readonly PluginUiEntry[]): void {
    const byId = new Map(entries.map((e) => [e.id, e]));
    for (const [id, cur] of this.loadedStyles) {
      if (styleSig(byId.get(id)) !== cur.sig) {
        for (const link of cur.links) link.remove();
        this.loadedStyles.delete(id);
      }
    }
    if (typeof document !== "undefined" && document.head) {
      for (const entry of entries) {
        const sig = styleSig(entry);
        if (!sig || this.loadedStyles.get(entry.id)?.sig === sig) continue;
        const ver = verQuery(entry.trustDigest);
        const links = (entry.styleUrls ?? []).map((url) => {
          const link = Object.assign(document.createElement("link"), {
            rel: "stylesheet",
            href: `${url}${ver}`,
          });
          link.dataset.pluginStyle = entry.id;
          document.head.append(link);
          return link;
        });
        this.loadedStyles.set(entry.id, { sig, links });
      }
    }
    for (const [id, loaded] of this.loadedModules) {
      if (moduleSig(byId.get(id)) !== loaded.sig) {
        this.unloadModule(id, loaded);
        this.loadedModules.delete(id);
      }
    }
    for (const entry of entries) {
      const sig = moduleSig(entry);
      if (!sig || this.loadedModules.get(entry.id)?.sig === sig) continue;
      const slot: LoadedExtension = { sig, cssKeys: new Set() };
      this.loadedModules.set(entry.id, slot);
      void this.loadModule(entry, slot);
    }
  }

  disposeAll(): void {
    for (const cur of this.loadedStyles.values()) for (const l of cur.links) l.remove();
    this.loadedStyles.clear();
    for (const [id, loaded] of this.loadedModules) this.unloadModule(id, loaded);
    this.loadedModules.clear();
  }

  private clearCss(keys: Set<string>): void {
    if (typeof document !== "undefined") {
      for (const k of keys) document.documentElement.style.removeProperty(k);
    }
    keys.clear();
  }

  private unloadModule(pluginId: string, loaded: LoadedExtension): void {
    try {
      loaded.disposeFn?.();
    } catch {}
    try {
      void loaded.module?.deactivate?.();
    } catch {}
    this.clearCss(loaded.cssKeys);
    this.registry.clearPlugin(pluginId);
  }

  private async loadModule(entry: PluginUiEntry, slot: LoadedExtension): Promise<void> {
    if (!entry.extensionUrl) return;
    try {
      const mod = await this.importer(`${entry.extensionUrl}${verQuery(entry.trustDigest)}`);
      if (this.loadedModules.get(entry.id) !== slot) return;
      slot.module = mod;
      const cleanup = await mod.activate?.(this.createContext(entry, slot));
      if (this.loadedModules.get(entry.id) !== slot) {
        if (typeof cleanup === "function") cleanup();
        return;
      }
      if (typeof cleanup === "function") slot.disposeFn = cleanup;
    } catch (err) {
      console.warn(`[haltd-plugin:${entry.id}] failed to load frontend extension`, err);
    }
  }

  private createContext(entry: PluginUiEntry, slot: LoadedExtension): HaltdPluginModuleContext {
    return {
      pluginId: entry.id,
      preact: { h, Fragment, hooks, signal },
      registerExtension: (ext) =>
        this.registry.registerExtension({
          ...ext,
          id: ext.id.startsWith(`${entry.id}:`) ? ext.id : `${entry.id}:${ext.id}`,
          pluginId: entry.id,
        }),
      theme: {
        setCssVars: (vars) => {
          if (typeof document === "undefined") return;
          for (const [k, v] of Object.entries(vars)) {
            if (!k.startsWith("--")) continue;
            if (v === null) {
              document.documentElement.style.removeProperty(k);
              slot.cssKeys.delete(k);
            } else {
              document.documentElement.style.setProperty(k, v);
              slot.cssKeys.add(k);
            }
          }
        },
        setCanvasThemePatch: (patch) => this.registry.setCanvasThemePatch(entry.id, patch),
        reset: () => {
          this.clearCss(slot.cssKeys);
          this.registry.setCanvasThemePatch(entry.id, null);
        },
      },
      ui: { ...this.ui, getContext: () => buildHostContextSnapshot(this.state, "view") },
      rpc: <T = unknown>(method: string, params: Record<string, unknown> = {}) =>
        callPluginRpc<T>(
          this.client,
          entry.id,
          entry.allowedRpcs,
          method,
          params,
          this.state.offlineView?.viewId,
          this.state.streamBuffer,
        ),
    };
  }
}
