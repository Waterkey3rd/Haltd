import type { Client, SeriesInfo } from "../client";
import { t } from "../i18n";
import {
  admitPreviewPlan,
  applyPreviewPlan,
  type CaptureSignal,
  clearPreviewPlan,
  expandPreviewExpr,
  pausePreviewPlan,
  planNotes,
  startPreviewRun,
  stopPreviewRun,
} from "../previewCapture";
import { nowSeconds, type TimelineState } from "./state";

export function previewMessage(text: string): void {
  const output = document.getElementById("preview-note");
  if (!output) return;
  output.textContent = text;
  output.title = text;
  output.hidden = !text;
}

/** Apply admitted signals live when connected, or hold a local draft offline. */
export async function editDraft(
  client: Client,
  state: TimelineState,
  signals: CaptureSignal[],
  rateHz = state.sampleRateHz,
): Promise<SeriesInfo[]> {
  if (state.previewRunId || state.previewBusy) throw new Error(t("tl.preview.busy"));
  const items = [...new Map(signals.map((s) => [s.expr, s])).values()];
  state.previewBusy = true;
  try {
    if (items.length === 0) {
      if (state.lastConnectedTarget) {
        await clearPreviewPlan(client);
      }
      if (state.previewRunId || client.channel !== "preview") throw new Error(t("tl.preview.busy"));
      state.previewDraft = [];
      state.sampleRateHz = rateHz;
      previewMessage("");
      return [];
    }
    if (rateHz === 0) {
      if (state.lastConnectedTarget && state.series.some((s) => s.seriesId >= 0)) {
        const paused = await pausePreviewPlan(client);
        if (state.previewRunId || client.channel !== "preview")
          throw new Error(t("tl.preview.busy"));
        state.previewDraft = paused.series;
        state.sampleRateHz = paused.rate.rateHz;
        previewMessage("");
        return paused.series;
      }
      const pausedDraft = items.map((item, i) => ({
        seriesId: -(i + 1),
        name: item.expr,
        root: item.expr,
        mode: item.mode ?? "auto",
        actualMode: "off",
        rateHz: 0,
        error: null,
        group: item.group ?? null,
        color: item.color ?? null,
      }));
      state.previewDraft = pausedDraft;
      state.sampleRateHz = 0;
      previewMessage("");
      return pausedDraft;
    }
    if (state.lastConnectedTarget) {
      const applied = await applyPreviewPlan(client, items, rateHz);
      if (state.previewRunId || client.channel !== "preview") throw new Error(t("tl.preview.busy"));
      state.previewDraft = applied.series;
      state.sampleRateHz = applied.rate.rateHz || rateHz;
      if (!state.playbackMeta) {
        state.followLive = true;
        state.clockPll.reset();
      }
      previewMessage(applied.notes);
      return applied.series;
    }
    const plan = await admitPreviewPlan(client, items, rateHz);
    if (state.previewRunId || client.channel !== "preview") throw new Error(t("tl.preview.busy"));
    const series = items.map((item, i) => ({
      seriesId: -(i + 1),
      name: item.expr,
      root: item.expr,
      mode: item.mode ?? "auto",
      actualMode: "none",
      rateHz: plan.signals[i]?.actualRateHz ?? 0,
      error: null,
      group: item.group ?? null,
      color: item.color ?? null,
    }));
    state.previewDraft = series;
    state.sampleRateHz = rateHz;
    previewMessage([t("tl.preview.ready"), planNotes(plan)].filter(Boolean).join(" · "));
    return series;
  } finally {
    state.previewBusy = false;
  }
}

export async function addPreviewExpr(
  client: Client,
  state: TimelineState,
  expr: string,
  mode: string,
  group: string | null,
): Promise<SeriesInfo[]> {
  if (mode === "rtt") throw new Error(t("tl.preview.rtt"));
  const leaves = state.lastConnectedTarget ? await expandPreviewExpr(client, expr) : [expr];
  const additions = leaves.map((leaf) => ({ expr: leaf, mode, group }));
  return editDraft(client, state, [...draftSignals(state), ...additions]);
}

export function draftSignals(state: TimelineState): CaptureSignal[] {
  const source = state.series.length > 0 ? state.series : (state.previewDraft ?? []);
  return source
    .filter((s) => s.mode !== "rtt" && s.actualMode !== "rtt")
    .map(({ name, mode, group, color }) => ({
      expr: name,
      mode,
      group,
      color,
    }));
}

export async function pinPreviewCursors(client: Client, state: TimelineState): Promise<void> {
  if (!state.previewRunId || client.channel !== "preview") return;
  const a = state.cursorA;
  const b = state.cursorB;
  if (a === null || b === null || a === b) return previewMessage(t("tl.preview.cursors"));
  try {
    await client.call("preview.run.pin", {
      runId: state.previewRunId,
      timelineRelative: true,
      plannedStartNs: Math.round(Math.min(a, b) * 1e9),
      plannedEndNs: Math.round(Math.max(a, b) * 1e9),
    });
    previewMessage(t("tl.preview.pinned"));
  } catch (error) {
    previewMessage(String(error));
  }
}

export async function togglePreviewRecord(
  client: Client,
  state: TimelineState,
  hooks: {
    syncRecordButton: (active: boolean) => void;
    syncFollowButton?: () => void;
    stopFollowing: () => void;
    loadSeries: () => Promise<void>;
    onRecordingStopped?: (info: {
      path: string;
      startedNs?: number;
      samples: number;
      dropped?: number;
    }) => void;
  },
): Promise<void> {
  if (state.previewBusy) return;
  state.previewBusy = true;
  state.recordActionSeq++;
  try {
    if (state.previewRunId) {
      const result = await stopPreviewRun(client, state.previewRunId);
      state.previewRunId = undefined;
      state.recordingStartedAt = null;
      hooks.syncRecordButton(false);
      hooks.stopFollowing();
      previewMessage(t("tl.rec.savedMsg", result));
      hooks.onRecordingStopped?.(result);
    } else {
      const run = await startPreviewRun(
        client,
        draftSignals(state),
        state.sampleRateHz,
        state.workspace,
      );
      state.previewRunId = run.runId;
      state.recordingStartedAt = nowSeconds(state);
      state.recordingSamples = 0;
      state.recordingDropped = 0;
      if (!state.playbackMeta) {
        state.followLive = true;
        state.clockPll.reset();
        hooks.syncFollowButton?.();
      }
      hooks.syncRecordButton(true);
      previewMessage(run.notes || run.runId);
    }
    await hooks.loadSeries();
  } catch (error) {
    previewMessage(String(error));
  } finally {
    state.recordActionSeq++;
    state.previewBusy = false;
  }
}
