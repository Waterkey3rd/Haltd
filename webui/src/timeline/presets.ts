/**
 * Pure Timeline preset serialization/dirty checks and headless `PresetController`.
 * Declarative preset popover & empty-state chips live in `ui/TopPopovers.tsx` and `ui/TrackWorkspace.tsx`.
 */

import { applyRttPlots, splitPresetSignals } from "../captureClient";
import type { Client } from "../client";
import { t } from "../i18n";
import type { PresetSignal, PresetTrack, TimelinePreset, TimelinePresetFile } from "../protocol";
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

export interface PresetSnapshot {
  readonly presets: readonly TimelinePreset[];
  readonly activePreset: string | null;
  readonly sourcePath: string | null;
}

export interface PresetUiCallbacks {
  loadSeries: () => Promise<void>;
  refresh: () => Promise<void>;
  rebuild: () => void;
  showRateReply: (rate: { rateHz: number; maxHz: number }) => void;
  setMeasureText: (text: string) => void;
  getRateHz?: () => number | null;
  onChange?: (snapshot: PresetSnapshot) => void;
  onApplied?: () => void;
}

export class PresetController {
  private presets: TimelinePreset[] = [];
  private activePreset: string | null = null;
  private sourcePath: string | null = null;

  constructor(
    private readonly client: Client,
    private readonly state: TimelineState,
    private readonly callbacks: PresetUiCallbacks,
  ) {}

  getSnapshot(): PresetSnapshot {
    return {
      presets: this.presets,
      activePreset: this.activePreset,
      sourcePath: this.sourcePath,
    };
  }

  private currentRateHz(): number | null {
    return this.callbacks.getRateHz ? this.callbacks.getRateHz() : null;
  }

  private wsParam(): Record<string, string> {
    return this.state.workspace ? { workspace: this.state.workspace } : {};
  }

  private emit(): void {
    this.callbacks.onChange?.(this.getSnapshot());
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

  private applyFile(file: TimelinePresetFile): void {
    this.presets = file.presets ?? [];
    this.activePreset = file.activePreset ?? null;
    if (file.sourcePath !== undefined) this.sourcePath = file.sourcePath ?? null;
    this.state.activePresetName = this.activePreset;
    if (this.activePreset && !this.state.savedPresetSnapshot) {
      const match = this.presets.find((p) => p.name === this.activePreset);
      if (match) this.state.savedPresetSnapshot = presetSignature(match);
    }
    this.emit();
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
          if (cfg.heightPx && cfg.heightPx >= 80) {
            this.state.trackHeights.set(trackName, cfg.heightPx);
          }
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
      this.callbacks.onApplied?.();
      this.emit();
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

  async deletePreset(name: string): Promise<void> {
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

  async renamePreset(from: string, to: string): Promise<void> {
    const trimmed = to.trim();
    if (!trimmed || trimmed === from) return this.emit();
    try {
      const file = await this.client.call<TimelinePresetFile>("timeline.presets.rename", {
        ...this.wsParam(),
        from,
        to: trimmed,
      });
      if (this.state.activePresetName === from) this.state.activePresetName = trimmed;
      this.applyFile(file);
      this.callbacks.setMeasureText(t("tl.presets.renamed", { from, to: trimmed }));
    } catch (error) {
      this.callbacks.setMeasureText(String(error));
    }
  }
}
