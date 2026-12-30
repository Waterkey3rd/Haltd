import { applyRttPlots, splitPresetSignals } from "../captureClient";
import type { Client } from "../client";
import { t } from "../i18n";
import type { PresetSignal, PresetTrack, TimelinePreset, TimelinePresetFile } from "../protocol";
import { byId, el, hideIds, monoSvg, onOutsideClick } from "./dom";
import { isOfflineQueuedSeries } from "./legend";
import { draftSignals, editDraft } from "./planDraft";
import { isServerSeries } from "./seriesSource";
import {
  DEFAULT_TRACK_HEIGHT,
  effectiveGroupOf,
  getGroupYScale,
  saveTrackHeights,
  type TimelineState,
} from "./state";
import { syncDivisionControls } from "./toolbar";

export type { PresetSignal, PresetTrack, TimelinePreset, TimelinePresetFile };

export function buildPresetFromState(
  name: string,
  state: TimelineState,
  rateHz: number | null,
): TimelinePreset {
  const signals: PresetSignal[] = state.series.map((item) => {
    const isRtt = item.actualMode === "rtt" || item.mode === "rtt";
    return {
      kind: isRtt ? "rtt" : "expr",
      expr: item.name,
      mode: isRtt ? "rtt" : (item.mode ?? "auto"),
      group: item.group ?? null,
      color: item.color ?? null,
      hidden: state.hidden.has(item.seriesId),
    };
  });

  const tracks: Record<string, PresetTrack> = {};
  for (const trackName of [
    ...new Set(state.series.map((s) => effectiveGroupOf(state, s))),
  ].sort()) {
    const cfg = getGroupYScale(state, trackName);
    const heightPx =
      state.tracks.find((tr) => tr.name === trackName)?.heightPx ??
      state.trackHeights.get(trackName) ??
      DEFAULT_TRACK_HEIGHT;
    tracks[trackName] = {
      autoY: cfg.auto,
      yMin: cfg.auto ? null : cfg.min,
      yMax: cfg.auto ? null : cfg.max,
      heightPx: Math.round(heightPx),
      collapsed: cfg.collapsed,
    };
  }

  return {
    name,
    updatedAt: new Date().toISOString(),
    rateHz,
    division: state.division,
    splitLanes: state.splitLanes,
    showBands: state.showBands,
    signals,
    tracks,
  };
}

export function presetSignature(preset: TimelinePreset): string {
  return JSON.stringify({
    rateHz: preset.rateHz,
    splitLanes: preset.splitLanes,
    showBands: preset.showBands,
    signals: preset.signals.map(({ kind, expr, mode, group, color, hidden }) => ({
      kind,
      expr,
      mode,
      group,
      color,
      hidden,
    })),
    tracks: Object.keys(preset.tracks)
      .sort()
      .map((key) => {
        const { autoY, yMin, yMax, heightPx, collapsed } = preset.tracks[key];
        return [key, { autoY, yMin, yMax, heightPx, collapsed }];
      }),
  });
}

export function isPresetDirty(state: TimelineState, rateHz: number | null): boolean {
  if (!state.activePresetName || !state.savedPresetSnapshot) return false;
  return (
    presetSignature(buildPresetFromState(state.activePresetName, state, rateHz)) !==
    state.savedPresetSnapshot
  );
}

export interface PresetUiCallbacks {
  loadSeries: () => Promise<void>;
  refresh: () => Promise<void>;
  rebuild: () => void;
  showRateReply: (rate: { rateHz: number; maxHz: number }) => void;
  setMeasureText: (text: string) => void;
}

const SVG_EDIT =
  "M12.15 2.15a1.5 1.5 0 0 1 2.12 2.12l-7.9 7.9-2.83.71.71-2.83 7.9-7.9zm1.06 1.06a.5.5 0 0 0-.71 0l-.88.88.71.71.88-.88a.5.5 0 0 0 0-.71zm-1.41 1.41l-6.6 6.6-.29 1.15 1.15-.29 6.6-6.6-.86-.86z";
const SVG_TRASH =
  "M5.5 2a.5.5 0 0 1 .5-.5h4a.5.5 0 0 1 .5.5v1h3a.5.5 0 0 1 0 1h-.6l-.7 8.6a1.5 1.5 0 0 1-1.5 1.4H5.3a1.5 1.5 0 0 1-1.5-1.4L3.1 4H2.5a.5.5 0 0 1 0-1h3V2zm1 1h3V2.5h-3V3zm-2.4 1l.68 8.5a.5.5 0 0 0 .5.47h5.44a.5.5 0 0 0 .5-.47L11.9 4H4.1z";

export class PresetController {
  private presets: TimelinePreset[] = [];
  private activePreset: string | null = null;
  private sourcePath: string | null = null;
  private renamingName: string | null = null;

  constructor(
    private readonly client: Client,
    private readonly state: TimelineState,
    private readonly callbacks: PresetUiCallbacks,
  ) {
    this.wireDom();
  }

  private currentRateHz(): number | null {
    const val = Number(byId<HTMLSelectElement>("rate")?.value ?? "");
    return byId<HTMLSelectElement>("rate")?.value && Number.isFinite(val) ? val : null;
  }

  private wsParam(): Record<string, string> {
    return this.state.workspace ? { workspace: this.state.workspace } : {};
  }

  async refreshFromServer(loadActive = false): Promise<void> {
    try {
      this.applyFile(
        await this.client.call<TimelinePresetFile>("timeline.presets.list", this.wsParam()),
      );
      if (
        !this.state.previewRunId &&
        !this.state.series.some((s) => isServerSeries(s) && s.actualMode !== "rtt") &&
        (loadActive || this.state.planDraft === undefined)
      ) {
        const active = this.presets.find((p) => p.name === this.activePreset);
        if (active && this.state.lastConnectedTarget) await this.applyPreset(active, true);
      }
    } catch {
      // Ignore if backend unavailable yet
    }
  }

  syncDirtyIndicator(): void {
    const label = byId("preset-label");
    if (label) label.textContent = this.state.activePresetName ?? t("tl.presets.label");
    const dirty = isPresetDirty(this.state, this.currentRateHz());
    const dirtyDot = byId("preset-dirty");
    if (dirtyDot) dirtyDot.hidden = !dirty;
    const btn = byId("preset-btn");
    if (btn) {
      btn.title = this.state.activePresetName
        ? t("tl.presets.btnTitleActive", {
            name: this.state.activePresetName,
            dirty: dirty ? t("tl.presets.dirtySuffix") : "",
          })
        : t("tl.presets.title");
    }
  }

  renderEmptyQuickLaunch(): void {
    const wrap = byId("empty-presets");
    if (!wrap) return;
    wrap.hidden = this.presets.length === 0;
    if (this.presets.length === 0) {
      wrap.replaceChildren();
      return;
    }
    wrap.replaceChildren(
      el("span", { cls: "empty-presets-label", text: t("tl.presets.workspaceLabel") }),
      ...this.presets.slice(0, 8).map((preset) =>
        el("button", {
          type: "button",
          cls: "mini-btn empty-preset-chip",
          text: `${preset.name} (${preset.signals.length}${preset.rateHz !== null ? ` · ${preset.rateHz} Hz` : ""})`,
          onclick: () => void this.applyPreset(preset, true),
        }),
      ),
    );
  }

  closePopover(): void {
    hideIds("preset-popover");
    this.renamingName = null;
  }

  private applyFile(file: TimelinePresetFile): void {
    this.presets = file.presets ?? [];
    this.activePreset = file.activePreset ?? null;
    if (file.sourcePath !== undefined) this.sourcePath = file.sourcePath ?? null;
    this.state.activePresetName = this.activePreset;
    if (this.activePreset && !this.state.savedPresetSnapshot) {
      const match = this.presets.find((p) => p.name === this.activePreset);
      if (match) this.state.savedPresetSnapshot = presetSignature(match);
    }
    this.syncDirtyIndicator();
    this.renderPopoverList();
    this.renderEmptyQuickLaunch();
  }

  async applyPreset(preset: TimelinePreset, replace: boolean): Promise<void> {
    this.callbacks.setMeasureText(
      t(replace ? "tl.presets.loading" : "tl.presets.appending", { name: preset.name }),
    );
    try {
      const { ram, rtt } = splitPresetSignals(preset.signals);
      const returned =
        (await editDraft(
          this.client,
          this.state,
          replace ? ram : [...draftSignals(this.state), ...ram],
          replace ? (preset.rateHz ?? this.state.sampleRateHz) : this.state.sampleRateHz,
        )) ?? [];
      if (this.state.lastConnectedTarget) await applyRttPlots(this.client, rtt, replace);

      if (replace) {
        this.state.soloSeriesId = null;
        this.state.selectedSeriesId = null;
        this.state.selectedTrack = null;
        this.state.hidden.clear();
        this.state.splitLanes = preset.splitLanes;
        this.state.showBands = preset.showBands;
        if (preset.division && preset.division > 0) this.state.division = preset.division;
        const layoutBtn = byId<HTMLButtonElement>("layout-mode");
        if (layoutBtn) {
          layoutBtn.textContent = t(
            this.state.splitLanes ? "tl.layout.split" : "tl.layout.grouped",
          );
          layoutBtn.setAttribute("aria-pressed", String(this.state.splitLanes));
        }
        byId("toggle-band")?.setAttribute("aria-pressed", String(this.state.showBands));
        syncDivisionControls(this.state);
        if (preset.rateHz !== null) {
          const rate = await this.client.call<{ rateHz: number; maxHz: number }>("timeline.rate");
          this.callbacks.showRateReply({ ...rate, rateHz: this.state.sampleRateHz });
        }
        this.state.groupYScales.clear();
        for (const [trackName, cfg] of Object.entries(preset.tracks ?? {})) {
          this.state.groupYScales.set(trackName, {
            auto: cfg.autoY,
            min: cfg.yMin ?? -1,
            max: cfg.yMax ?? 1,
            collapsed: cfg.collapsed,
          });
          if (cfg.heightPx && cfg.heightPx >= 80)
            this.state.trackHeights.set(trackName, cfg.heightPx);
        }
        saveTrackHeights(this.state.trackHeights);
        if (this.activePreset !== preset.name) {
          const file = await this.client.call<TimelinePresetFile>("timeline.presets.setActive", {
            ...this.wsParam(),
            name: preset.name,
          });
          this.activePreset = file.activePreset;
        }
        this.state.activePresetName = preset.name;
        this.state.savedPresetSnapshot = presetSignature(preset);
      }

      await this.callbacks.loadSeries();
      const hiddenExprs = new Set(preset.signals.filter((s) => s.hidden).map((s) => s.expr));
      for (const s of replace ? this.state.series : returned) {
        if (hiddenExprs.has(s.name)) this.state.hidden.add(s.seriesId);
      }
      this.callbacks.rebuild();
      await this.callbacks.refresh();

      const failed = returned.filter((s) => Boolean(s.error) && !isOfflineQueuedSeries(s)).length;
      if (replace && failed === 0) {
        this.state.savedPresetSnapshot = presetSignature(
          buildPresetFromState(preset.name, this.state, this.currentRateHz()),
        );
      }
      this.callbacks.setMeasureText(
        failed > 0
          ? t("tl.presets.appliedUnresolved", { name: preset.name, count: failed })
          : t(replace ? "tl.presets.loaded" : "tl.presets.appended", {
              name: preset.name,
              count: preset.signals.length,
            }),
      );
      this.closePopover();
      this.syncDirtyIndicator();
      this.renderPopoverList();
    } catch (error) {
      this.callbacks.setMeasureText(String(error));
    }
  }

  async savePresetAs(name: string, overwriteName?: string): Promise<void> {
    const trimmed = name.trim();
    if (!trimmed) return this.callbacks.setMeasureText(t("tl.presets.enterName"));
    const preset = buildPresetFromState(trimmed, this.state, this.currentRateHz());
    try {
      const file = await this.client.call<TimelinePresetFile>("timeline.presets.save", {
        ...this.wsParam(),
        preset,
        ...(overwriteName ? { overwriteName } : {}),
      });
      this.state.activePresetName = trimmed;
      this.state.savedPresetSnapshot = presetSignature(preset);
      this.applyFile(file);
      this.callbacks.setMeasureText(
        t("tl.presets.saved", { name: trimmed, count: preset.signals.length }),
      );
    } catch (error) {
      this.callbacks.setMeasureText(String(error));
    }
  }

  private async deletePreset(name: string): Promise<void> {
    try {
      const file = await this.client.call<TimelinePresetFile>("timeline.presets.delete", {
        ...this.wsParam(),
        name,
      });
      if (this.state.activePresetName === name) {
        this.state.activePresetName = null;
        this.state.savedPresetSnapshot = null;
      }
      this.applyFile(file);
      this.callbacks.setMeasureText(t("tl.presets.deleted", { name }));
    } catch (error) {
      this.callbacks.setMeasureText(String(error));
    }
  }

  private async renamePreset(from: string, to: string): Promise<void> {
    const trimmed = to.trim();
    if (!trimmed || trimmed === from) {
      this.renamingName = null;
      return this.renderPopoverList();
    }
    try {
      const file = await this.client.call<TimelinePresetFile>("timeline.presets.rename", {
        ...this.wsParam(),
        from,
        to: trimmed,
      });
      if (this.state.activePresetName === from) this.state.activePresetName = trimmed;
      this.renamingName = null;
      this.applyFile(file);
      this.callbacks.setMeasureText(t("tl.presets.renamed", { from, to: trimmed }));
    } catch (error) {
      this.callbacks.setMeasureText(String(error));
    }
  }

  private openPopover(focusInput = false): void {
    const pop = byId("preset-popover");
    const btn = byId("preset-btn");
    if (!pop || !btn) return;
    hideIds("export-popover", "events-popover");
    const rect = btn.getBoundingClientRect();
    Object.assign(pop.style, {
      left: `${Math.max(8, Math.min(rect.left, window.innerWidth - 348))}px`,
      top: `${rect.bottom + 4}px`,
      right: "auto",
      bottom: "auto",
    });
    pop.hidden = false;
    this.renderPopoverList();
    if (focusInput) {
      const input = byId<HTMLInputElement>("preset-new-name");
      if (input) {
        input.value = this.state.activePresetName ?? "";
        input.focus();
        input.select();
      }
    }
  }

  renderPopoverList(): void {
    const srcEl = byId("preset-source-path");
    if (srcEl) {
      if (this.sourcePath) {
        const ws = this.state.workspace?.replace(/\/$/, "");
        srcEl.textContent =
          ws && this.sourcePath.startsWith(`${ws}/`)
            ? this.sourcePath.slice(ws.length + 1)
            : this.sourcePath;
        srcEl.title = this.sourcePath;
        srcEl.hidden = false;
      } else {
        srcEl.textContent = t("tl.presets.sourceGlobal");
        srcEl.hidden = Boolean(this.state.workspace);
      }
    }
    const list = byId("preset-list");
    if (!list) return;
    if (this.presets.length === 0) {
      list.replaceChildren(el("div", { cls: "drawer-empty", text: t("tl.presets.empty") }));
      return;
    }
    list.replaceChildren(
      ...this.presets.map((preset) => {
        const cls = preset.name === this.activePreset ? "preset-row is-active" : "preset-row";
        if (this.renamingName === preset.name) {
          const input = el("input", {
            type: "text",
            cls: "preset-rename-input",
            value: preset.name,
          });
          const commit = () => void this.renamePreset(preset.name, input.value);
          input.addEventListener("keydown", (e) => {
            if (e.key === "Enter") {
              e.preventDefault();
              commit();
            } else if (e.key === "Escape") {
              e.preventDefault();
              this.renamingName = null;
              this.renderPopoverList();
            }
          });
          input.addEventListener("blur", commit);
          queueMicrotask(() => {
            input.focus();
            input.select();
          });
          return el("div", { cls }, input);
        }
        return el(
          "div",
          { cls },
          el(
            "button",
            {
              type: "button",
              cls: "preset-row-main",
              title: t("tl.presets.loadTitle", { name: preset.name }),
              onclick: () => void this.applyPreset(preset, true),
            },
            el("span", { cls: "preset-row-name", text: preset.name }),
            el("span", {
              cls: "preset-row-meta",
              text: `${preset.signals.length} sig${preset.rateHz !== null ? ` · ${preset.rateHz}Hz` : ""}`,
            }),
          ),
          el("button", {
            type: "button",
            cls: "mini-btn preset-row-act",
            text: "+",
            title: t("tl.presets.appendTitle", { name: preset.name }),
            onclick: (e) => {
              e.stopPropagation();
              void this.applyPreset(preset, false);
            },
          }),
          el(
            "button",
            {
              type: "button",
              cls: "mini-btn preset-row-act",
              title: t("tl.presets.renameTitle", { name: preset.name }),
              onclick: (e) => {
                e.stopPropagation();
                this.renamingName = preset.name;
                this.renderPopoverList();
              },
            },
            monoSvg(SVG_EDIT),
          ),
          el(
            "button",
            {
              type: "button",
              cls: "mini-btn preset-row-act danger-hover",
              title: t("tl.presets.deleteTitle", { name: preset.name }),
              onclick: (e) => {
                e.stopPropagation();
                void this.deletePreset(preset.name);
              },
            },
            monoSvg(SVG_TRASH),
          ),
        );
      }),
    );
  }

  private wireDom(): void {
    const pop = byId("preset-popover");
    byId("preset-btn")?.addEventListener("click", () => {
      if (pop && !pop.hidden) this.closePopover();
      else {
        this.openPopover(false);
        void this.refreshFromServer();
      }
    });
    byId("preset-save")?.addEventListener("click", () => {
      if (this.state.activePresetName) {
        void this.savePresetAs(this.state.activePresetName, this.state.activePresetName);
      } else {
        this.openPopover(true);
      }
    });
    byId("preset-close")?.addEventListener("click", () => this.closePopover());
    byId<HTMLFormElement>("preset-save-form")?.addEventListener("submit", (event) => {
      event.preventDefault();
      const input = byId<HTMLInputElement>("preset-new-name");
      if (!input) return;
      void this.savePresetAs(input.value);
      input.value = "";
    });
    onOutsideClick("preset-popover", ["preset-btn", "preset-save"], () => this.closePopover());
    window.addEventListener("focus", () => void this.refreshFromServer());
  }
}
