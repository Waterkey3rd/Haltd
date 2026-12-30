/**
 * Hot-loadable runtime for trusted frontend plugin stylesheets (`ui.styles`)
 * and ES Module extensions (`ui.extension`).
 *
 * Only plugins already verified as `trusted` by the Rust daemon receive
 * `styleUrls` / `extensionUrl` from `plugin.list`. Disabling or removing a
 * plugin automatically disposes its extensions, CSS vars, canvas patches, and
 * `<link>` stylesheets with zero leaks.
 */

import { signal } from "@preact/signals";
import { Fragment, h } from "preact";
import * as hooks from "preact/hooks";
import type { Client } from "../../client";
import type { CanvasTheme } from "../../theme";
import { buildHostContextSnapshot, type HostContextSnapshot } from "../plugins/bridge";
import { isPluginRpcAllowed, type PluginUiEntry } from "../plugins/permissions";
import type { TimelineState } from "../state";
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

    // 1. Clean up removed or changed stylesheets.
    for (const [id, cur] of this.loadedStyles) {
      const next = byId.get(id);
      const nextSig = this.styleSig(next);
      if (!next || nextSig !== cur.sig) {
        for (const link of cur.links) link.remove();
        this.loadedStyles.delete(id);
      }
    }
    if (typeof document !== "undefined" && document.head) {
      for (const entry of entries) {
        const urls = entry.styleUrls ?? [];
        if (urls.length === 0) continue;
        const sig = this.styleSig(entry);
        if (this.loadedStyles.get(entry.id)?.sig === sig) continue;
        const ver = entry.trustDigest ? `?v=${encodeURIComponent(entry.trustDigest)}` : "";
        const links = urls.map((url) => {
          const link = document.createElement("link");
          link.rel = "stylesheet";
          link.href = `${url}${ver}`;
          link.dataset.pluginStyle = entry.id;
          document.head.append(link);
          return link;
        });
        this.loadedStyles.set(entry.id, { sig, links });
      }
    }

    // 2. Unload removed or updated ES-module extensions.
    for (const [id, loaded] of this.loadedModules) {
      const next = byId.get(id);
      const nextSig = this.moduleSig(next);
      if (!next?.extensionUrl || nextSig !== loaded.sig) {
        this.unloadModule(id, loaded);
        this.loadedModules.delete(id);
      }
    }

    // 3. Load newly discovered trusted ES-module extensions.
    for (const entry of entries) {
      if (!entry.extensionUrl) continue;
      const sig = this.moduleSig(entry);
      if (this.loadedModules.get(entry.id)?.sig === sig) continue;
      const slot: LoadedExtension = { sig, cssKeys: new Set() };
      this.loadedModules.set(entry.id, slot);
      void this.loadModule(entry, slot);
    }
  }

  disposeAll(): void {
    for (const cur of this.loadedStyles.values()) {
      for (const link of cur.links) link.remove();
    }
    this.loadedStyles.clear();
    for (const [id, loaded] of this.loadedModules) {
      this.unloadModule(id, loaded);
    }
    this.loadedModules.clear();
  }

  private styleSig(entry?: PluginUiEntry): string {
    if (!entry?.styleUrls?.length) return "";
    return `${entry.trustDigest ?? ""}|${entry.styleUrls.join(",")}`;
  }

  private moduleSig(entry?: PluginUiEntry): string {
    if (!entry?.extensionUrl) return "";
    return `${entry.trustDigest ?? ""}|${entry.extensionUrl}|${entry.allowedRpcs.join(",")}`;
  }

  private unloadModule(pluginId: string, loaded: LoadedExtension): void {
    try {
      loaded.disposeFn?.();
    } catch {
      // Isolate plugin cleanup failures
    }
    try {
      void loaded.module?.deactivate?.();
    } catch {
      // Isolate plugin cleanup failures
    }
    if (typeof document !== "undefined") {
      for (const key of loaded.cssKeys) {
        document.documentElement.style.removeProperty(key);
      }
    }
    loaded.cssKeys.clear();
    this.registry.clearPlugin(pluginId);
  }

  private async loadModule(entry: PluginUiEntry, slot: LoadedExtension): Promise<void> {
    if (!entry.extensionUrl) return;
    const ver = entry.trustDigest ? `?v=${encodeURIComponent(entry.trustDigest)}` : "";
    const url = `${entry.extensionUrl}${ver}`;
    try {
      const mod = await this.importer(url);
      if (this.loadedModules.get(entry.id) !== slot) return;
      slot.module = mod;
      const ctx = this.createContext(entry, slot);
      const cleanup = await mod.activate?.(ctx);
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
    const allowedRpcs = entry.allowedRpcs;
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
          if (typeof document !== "undefined") {
            for (const k of slot.cssKeys) document.documentElement.style.removeProperty(k);
          }
          slot.cssKeys.clear();
          this.registry.setCanvasThemePatch(entry.id, null);
        },
      },
      ui: {
        ...this.ui,
        getContext: () => buildHostContextSnapshot(this.state, "view"),
      },
      rpc: async <T = unknown>(method: string, params: Record<string, unknown> = {}) => {
        if (!isPluginRpcAllowed(method, allowedRpcs)) {
          throw new Error(`RPC ${method} is not declared in plugin manifest`);
        }
        const { _pluginToken: _ignored, ...clean } = params;
        const offlineViewId = this.state.offlineView?.viewId;
        const viewScoped =
          offlineViewId !== undefined &&
          (method === "analysis.spectrum" ||
            method === "timeline.query" ||
            method === "timeline.stats" ||
            method === "timeline.search" ||
            method === "events.query");
        return this.client.call<T>(method, {
          ...clean,
          ...(viewScoped && clean.viewId === undefined ? { viewId: offlineViewId } : {}),
          _uiPluginId: entry.id,
        });
      },
    };
  }
}
