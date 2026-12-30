/**
 * Unified declarative UI Extension & Contribution Registry (`@preact/signals`).
 *
 * Powers built-in Timeline panes (RTT, Cursors, Derived, FFT), sandboxed iframe
 * plugins (`haltd:contribute`), and trusted frontend ES-module/CSS plugins
 * (`ui.extension` / `ui.styles` / `window.__HALTD_UI__`).
 */

import { signal } from "@preact/signals";
import type { ComponentChildren } from "preact";
import type { SeriesInfo } from "../../client";
import type { CanvasTheme } from "../../theme";
import type { TimelineState, TrackRow } from "../state";
import { sanitizePluginContribution } from "./sanitize";

export { sanitizePluginContribution };

export type AnnotationSeverity = "info" | "warn" | "error";
export type StatusTone = "neutral" | "info" | "warn" | "error" | "ok";

export interface PluginAnnotation {
  readonly id?: string;
  readonly kind: "hline" | "vline" | "region" | "span";
  readonly track?: string;
  readonly series?: string;
  readonly tSec?: number;
  readonly startSec?: number;
  readonly endSec?: number;
  readonly yValue?: number;
  readonly label?: string;
  readonly color?: string;
  readonly severity?: AnnotationSeverity;
  readonly dashed?: boolean;
}

export interface SignalDecoration {
  readonly match: string;
  readonly unit?: string;
  readonly badge?: string;
  readonly badgeTone?: Exclude<StatusTone, "neutral">;
  readonly precision?: number;
}

export interface RangeActionContext {
  readonly t0Sec: number;
  readonly t1Sec: number;
  readonly seriesId: number;
  readonly seriesName: string;
  readonly trackName: string;
}

export interface ContextMenuContext {
  readonly trackName: string;
  readonly tSec: number | null;
  readonly signal?: SeriesInfo;
}

export interface CanvasOverlayDrawContext {
  readonly ctx: CanvasRenderingContext2D;
  readonly state: TimelineState;
  readonly track: TrackRow;
  readonly xMin: number;
  readonly xMax: number;
  readonly left: number;
  readonly top: number;
  readonly width: number;
  readonly height: number;
  readonly dpr: number;
  readonly toX: (tSec: number) => number;
  readonly toY: (val: number) => number;
  readonly drawBadge: (
    ctx: CanvasRenderingContext2D,
    x: number,
    y: number,
    text: string,
    bgColor: string,
    textColor: string,
    align?: "center" | "left" | "right",
  ) => void;
}

export interface InspectorTabContribution {
  readonly id: string;
  readonly pluginId?: string;
  readonly title: () => string;
  readonly tooltip?: () => string;
  readonly badge?: () => string | number | null;
  readonly order?: number;
  readonly tall?: boolean;
  readonly when?: () => boolean;
  readonly render: () => ComponentChildren;
}

export interface SurfaceContribution {
  readonly id: string;
  readonly pluginId?: string;
  readonly title: () => string;
  readonly order?: number;
  readonly canSplit?: boolean;
  readonly render: (props: { compact: boolean; active: boolean }) => ComponentChildren;
}

export interface CommandContribution {
  readonly id: string;
  readonly pluginId?: string;
  readonly group: () => string;
  readonly label: () => string;
  readonly detail?: () => string;
  readonly shortcut?: string;
  readonly keywords?: string;
  readonly when?: () => boolean;
  readonly run: () => void | Promise<void>;
}

export interface CapsuleActionContribution {
  readonly id: string;
  readonly pluginId?: string;
  readonly label: () => string;
  readonly tooltip?: () => string;
  readonly primary?: boolean;
  readonly order?: number;
  readonly when?: (ctx: RangeActionContext) => boolean;
  readonly run: (ctx: RangeActionContext) => void | Promise<void>;
}

export interface ContextMenuContribution {
  readonly id: string;
  readonly pluginId?: string;
  readonly label: (ctx: ContextMenuContext) => string;
  readonly shortcut?: string;
  readonly order?: number;
  readonly when?: (ctx: ContextMenuContext) => boolean;
  readonly run: (ctx: ContextMenuContext) => void | Promise<void>;
}

export interface ToolbarActionContribution {
  readonly id: string;
  readonly pluginId?: string;
  readonly slot: "primary" | "more";
  readonly label: () => string;
  readonly tooltip?: () => string;
  readonly order?: number;
  readonly active?: () => boolean;
  readonly when?: () => boolean;
  readonly run: () => void | Promise<void>;
}

export interface StatusItemContribution {
  readonly id: string;
  readonly pluginId?: string;
  readonly text: () => string;
  readonly tooltip?: () => string;
  readonly tone?: StatusTone;
  readonly order?: number;
  readonly onClick?: () => void;
}

export interface CanvasOverlayContribution {
  readonly id: string;
  readonly pluginId?: string;
  readonly order?: number;
  readonly draw: (ctx: CanvasOverlayDrawContext) => void;
}

export interface UiExtension {
  readonly id: string;
  readonly pluginId?: string;
  readonly inspectorTabs?: readonly InspectorTabContribution[];
  readonly surfaces?: readonly SurfaceContribution[];
  readonly commands?: readonly CommandContribution[];
  readonly capsuleActions?: readonly CapsuleActionContribution[];
  readonly contextMenuItems?: readonly ContextMenuContribution[];
  readonly toolbarActions?: readonly ToolbarActionContribution[];
  readonly statusItems?: readonly StatusItemContribution[];
  readonly canvasOverlays?: readonly CanvasOverlayContribution[];
  readonly annotations?: readonly PluginAnnotation[];
  readonly signalDecorations?: readonly SignalDecoration[];
}

export interface SandboxedContributionPayload {
  readonly commands?: ReadonlyArray<{
    readonly id: string;
    readonly label: string;
    readonly detail?: string;
    readonly keywords?: string;
    readonly shortcut?: string;
    readonly openPlugin?: boolean;
  }>;
  readonly capsuleActions?: ReadonlyArray<{
    readonly id: string;
    readonly label: string;
    readonly tooltip?: string;
    readonly primary?: boolean;
    readonly openPlugin?: boolean;
  }>;
  readonly contextMenuItems?: ReadonlyArray<{
    readonly id: string;
    readonly label: string;
    readonly shortcut?: string;
    readonly requireSignal?: boolean;
    readonly openPlugin?: boolean;
  }>;
  readonly toolbarActions?: ReadonlyArray<{
    readonly id: string;
    readonly label: string;
    readonly tooltip?: string;
    readonly slot?: "primary" | "more";
    readonly active?: boolean;
    readonly openPlugin?: boolean;
  }>;
  readonly statusItems?: ReadonlyArray<{
    readonly id: string;
    readonly text: string;
    readonly tooltip?: string;
    readonly tone?: StatusTone;
    readonly commandId?: string;
    readonly openPlugin?: boolean;
  }>;
  readonly annotations?: readonly PluginAnnotation[];
  readonly signalDecorations?: readonly SignalDecoration[];
}

export type PluginCommandDispatcher = (
  pluginId: string,
  commandId: string,
  payload?: Record<string, unknown>,
  openPlugin?: boolean,
) => void;

const byOrder = <T extends { order?: number }>(list: T[]): T[] =>
  list.sort((a, b) => (a.order ?? 100) - (b.order ?? 100));

export class UiExtensionRegistry {
  readonly version = signal(0);
  private readonly extensions = new Map<string, UiExtension>();
  private readonly canvasPatches = new Map<string, Partial<CanvasTheme>>();
  private readonly overlayListeners = new Set<() => void>();
  private readonly themeListeners = new Set<() => void>();

  onOverlaysChanged(cb: () => void): () => void {
    this.overlayListeners.add(cb);
    return () => this.overlayListeners.delete(cb);
  }

  onThemeChanged(cb: () => void): () => void {
    this.themeListeners.add(cb);
    return () => this.themeListeners.delete(cb);
  }

  private bump(overlaysChanged: boolean, themeChanged = false): void {
    this.version.value = this.version.peek() + 1;
    if (overlaysChanged) {
      for (const cb of this.overlayListeners) cb();
    }
    if (themeChanged) {
      for (const cb of this.themeListeners) cb();
    }
  }

  setCanvasThemePatch(ownerId: string, patch: Partial<CanvasTheme> | null): void {
    if (!patch || Object.keys(patch).length === 0) {
      if (this.canvasPatches.delete(ownerId)) this.bump(true, true);
      return;
    }
    this.canvasPatches.set(ownerId, patch);
    this.bump(true, true);
  }

  applyCanvasThemePatches(base: CanvasTheme): CanvasTheme {
    if (this.canvasPatches.size === 0) return base;
    let merged: CanvasTheme = { ...base, palette: [...base.palette] };
    for (const patch of this.canvasPatches.values()) {
      merged = {
        ...merged,
        ...patch,
        palette: patch.palette ? [...patch.palette] : merged.palette,
      };
    }
    return merged;
  }

  registerExtension(ext: UiExtension): () => void {
    const prev = this.extensions.get(ext.id);
    this.extensions.set(ext.id, ext);
    const hasOv = Boolean(
      prev?.annotations?.length ||
        prev?.canvasOverlays?.length ||
        ext.annotations?.length ||
        ext.canvasOverlays?.length,
    );
    this.bump(hasOv);
    return () => {
      if (this.extensions.get(ext.id) === ext) {
        this.extensions.delete(ext.id);
        this.bump(Boolean(ext.annotations?.length || ext.canvasOverlays?.length));
      }
    };
  }

  unregisterExtension(id: string): void {
    const prev = this.extensions.get(id);
    if (!prev) return;
    this.extensions.delete(id);
    this.bump(Boolean(prev.annotations?.length || prev.canvasOverlays?.length));
  }

  clearPlugin(pluginId: string): void {
    let changed = false;
    let ov = false;
    let theme = false;
    for (const [id, ext] of this.extensions) {
      if (ext.pluginId === pluginId) {
        if (ext.annotations?.length || ext.canvasOverlays?.length) ov = true;
        this.extensions.delete(id);
        changed = true;
      }
    }
    if (this.canvasPatches.delete(pluginId)) {
      changed = true;
      ov = true;
      theme = true;
    }
    if (changed) this.bump(ov, theme);
  }

  applySandboxedContribution(
    pluginId: string,
    pluginTitle: string,
    rawPayload: unknown,
    dispatch: PluginCommandDispatcher,
  ): void {
    const c = sanitizePluginContribution(rawPayload);
    this.registerExtension({
      id: `plugin:${pluginId}:contribs`,
      pluginId,
      commands: (c.commands ?? []).map((cmd) => ({
        id: `${pluginId}:${cmd.id}`,
        pluginId,
        group: () => pluginTitle,
        label: () => cmd.label,
        detail: cmd.detail ? () => cmd.detail! : undefined,
        shortcut: cmd.shortcut,
        keywords: `${pluginTitle} ${pluginId} ${cmd.keywords ?? ""}`,
        run: () => dispatch(pluginId, cmd.id, undefined, cmd.openPlugin),
      })),
      capsuleActions: (c.capsuleActions ?? []).map((act, idx) => ({
        id: `${pluginId}:${act.id}`,
        pluginId,
        label: () => act.label,
        tooltip: act.tooltip ? () => act.tooltip! : undefined,
        primary: act.primary,
        order: 200 + idx,
        run: (ctx) => dispatch(pluginId, act.id, { range: ctx }, act.openPlugin),
      })),
      contextMenuItems: (c.contextMenuItems ?? []).map((item, idx) => ({
        id: `${pluginId}:${item.id}`,
        pluginId,
        label: () => item.label,
        shortcut: item.shortcut,
        order: 200 + idx,
        when: item.requireSignal ? (ctx) => Boolean(ctx.signal) : undefined,
        run: (ctx) =>
          dispatch(
            pluginId,
            item.id,
            {
              trackName: ctx.trackName,
              tSec: ctx.tSec,
              ...(ctx.signal
                ? { signal: { seriesId: ctx.signal.seriesId, name: ctx.signal.name } }
                : {}),
            },
            item.openPlugin,
          ),
      })),
      toolbarActions: (c.toolbarActions ?? []).map((act, idx) => ({
        id: `${pluginId}:${act.id}`,
        pluginId,
        slot: act.slot ?? "more",
        label: () => act.label,
        tooltip: act.tooltip ? () => act.tooltip! : undefined,
        order: 200 + idx,
        active: () => Boolean(act.active),
        run: () => dispatch(pluginId, act.id, undefined, act.openPlugin),
      })),
      statusItems: (c.statusItems ?? []).map((item, idx) => ({
        id: `${pluginId}:${item.id}`,
        pluginId,
        text: () => item.text,
        tooltip: item.tooltip ? () => item.tooltip! : undefined,
        tone: item.tone,
        order: 200 + idx,
        onClick: item.commandId
          ? () => dispatch(pluginId, item.commandId!, undefined, item.openPlugin)
          : undefined,
      })),
      annotations: c.annotations,
      signalDecorations: c.signalDecorations,
    });
  }

  private collect<T>(pick: (ext: UiExtension) => readonly T[] | undefined): T[] {
    const out: T[] = [];
    for (const ext of this.extensions.values()) {
      const list = pick(ext);
      if (list) out.push(...list);
    }
    return out;
  }

  getInspectorTabs = () =>
    byOrder(this.collect((e) => e.inspectorTabs).filter((t) => !t.when || t.when()));
  getSurfaces = () => byOrder(this.collect((e) => e.surfaces));
  getCommands = () => this.collect((e) => e.commands).filter((c) => !c.when || c.when());
  getCapsuleActions = (ctx: RangeActionContext) =>
    byOrder(this.collect((e) => e.capsuleActions).filter((a) => !a.when || a.when(ctx)));
  getContextMenuItems = (ctx: ContextMenuContext) =>
    byOrder(this.collect((e) => e.contextMenuItems).filter((i) => !i.when || i.when(ctx)));
  getToolbarActions = (slot?: "primary" | "more") =>
    byOrder(
      this.collect((e) => e.toolbarActions).filter(
        (a) => (!slot || a.slot === slot) && (!a.when || a.when()),
      ),
    );
  getStatusItems = () => byOrder(this.collect((e) => e.statusItems));
  getCanvasOverlays = () => byOrder(this.collect((e) => e.canvasOverlays));
  getAnnotations = () => this.collect((e) => e.annotations);

  async executeCommand(id: string): Promise<boolean> {
    const cmd = this.getCommands().find((c) => c.id === id);
    if (!cmd) return false;
    await cmd.run();
    return true;
  }

  matchSignalDecoration(seriesName: string): SignalDecoration | null {
    for (const ext of this.extensions.values()) {
      for (const dec of ext.signalDecorations ?? []) {
        if (dec.match.endsWith("*")) {
          if (seriesName.startsWith(dec.match.slice(0, -1))) return dec;
        } else if (dec.match === seriesName) {
          return dec;
        }
      }
    }
    return null;
  }
}

export interface HaltdGlobalUiApi {
  readonly version: 1;
  registerExtension(ext: UiExtension): () => void;
  unregisterExtension(id: string): void;
  executeCommand(id: string): Promise<boolean>;
  setCanvasThemePatch(ownerId: string, patch: Partial<CanvasTheme> | null): void;
}

export function installGlobalUiApi(registry: UiExtensionRegistry): HaltdGlobalUiApi {
  const api: HaltdGlobalUiApi = {
    version: 1,
    registerExtension: (ext) => registry.registerExtension(ext),
    unregisterExtension: (id) => registry.unregisterExtension(id),
    executeCommand: (id) => registry.executeCommand(id),
    setCanvasThemePatch: (ownerId, patch) => registry.setCanvasThemePatch(ownerId, patch),
  };
  if (typeof window !== "undefined") {
    (window as unknown as { __HALTD_UI__?: HaltdGlobalUiApi }).__HALTD_UI__ = api;
  }
  return api;
}
