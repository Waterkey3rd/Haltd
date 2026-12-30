import {
  admitPlan,
  applyPlan,
  type CaptureSignal,
  clearPlan,
  expandExpr,
  pausePlan,
  planNotes,
  ramCaptureSignals,
  startRun,
  stopRun,
} from "../captureClient";
import type { Client, SeriesInfo } from "../client";
import { t } from "../i18n";
import { isServerSeries } from "./seriesSource";
import { nowSeconds, type TimelineState } from "./state";

let statusSink: ((text: string) => void) | null = null;

export function bindStatusMessageSink(sink: ((text: string) => void) | null): void {
  statusSink = sink;
}

export function statusMessage(text: string): void {
  if (statusSink) {
    statusSink(text);
    return;
  }
  if (typeof document === "undefined") return;
  const output = document.getElementById("preview-note");
  if (!output) return;
  output.textContent = text;
  output.title = text;
  output.hidden = !text;
}

// Only a paused draft has no plan. A missing per-signal rate does not mean pause.
function draftSeries(
  items: readonly CaptureSignal[],
  plan: Awaited<ReturnType<typeof admitPlan>> | null,
): SeriesInfo[] {
  return items.map((item, i) => ({
    seriesId: -(i + 1),
    name: item.expr,
    root: item.expr,
    mode: item.mode ?? "auto",
    actualMode: plan === null ? "off" : "none",
    rateHz: plan?.signals[i]?.actualRateHz ?? 0,
    error: null,
    group: item.group ?? null,
    color: item.color ?? null,
  }));
}

/** Apply admitted signals live when connected, or hold a local draft offline. */
export async function editDraft(
  client: Client,
  state: TimelineState,
  signals: CaptureSignal[],
  rateHz = state.sampleRateHz,
  clearRtt = false,
): Promise<SeriesInfo[]> {
  if (state.previewRunId || state.previewBusy) throw new Error(t("tl.preview.busy"));
  const items = [...new Map(signals.map((s) => [s.expr, s])).values()];
  state.previewBusy = true;
  try {
    if (items.length === 0) {
      await clearPlan(client, clearRtt);
      if (state.previewRunId || client.channel !== "v2") throw new Error(t("tl.preview.busy"));
      state.planDraft = [];
      state.sampleRateHz = rateHz;
      statusMessage("");
      return [];
    }
    if (rateHz === 0) {
      if (state.lastConnectedTarget && state.series.some(isServerSeries)) {
        const paused = await pausePlan(client);
        if (state.previewRunId || client.channel !== "v2") throw new Error(t("tl.preview.busy"));
        state.planDraft = paused.series;
        state.sampleRateHz = paused.rate.rateHz;
        statusMessage("");
        return paused.series;
      }
      const pausedDraft = draftSeries(items, null);
      state.planDraft = pausedDraft;
      state.sampleRateHz = 0;
      statusMessage("");
      return pausedDraft;
    }
    if (state.lastConnectedTarget) {
      const applied = await applyPlan(client, items, rateHz);
      if (state.previewRunId || client.channel !== "v2") throw new Error(t("tl.preview.busy"));
      state.planDraft = applied.series;
      state.sampleRateHz = applied.rate.rateHz || rateHz;
      state.followLive = true;
      state.clockPll.reset();
      statusMessage(applied.notes);
      return applied.series;
    }
    const plan = await admitPlan(client, items, rateHz);
    if (state.previewRunId || client.channel !== "v2") throw new Error(t("tl.preview.busy"));
    const series = draftSeries(items, plan);
    state.planDraft = series;
    state.sampleRateHz = rateHz;
    statusMessage([t("tl.preview.ready"), planNotes(plan)].filter(Boolean).join(" · "));
    return series;
  } finally {
    state.previewBusy = false;
  }
}

export async function addSignalExpr(
  client: Client,
  state: TimelineState,
  expr: string,
  mode: string,
  group: string | null,
): Promise<SeriesInfo[]> {
  const leaves = state.lastConnectedTarget ? await expandExpr(client, expr) : [expr];
  const additions = leaves.map((leaf) => ({ expr: leaf, mode, group }));
  return editDraft(client, state, [...draftSignals(state), ...additions]);
}

export function draftSignals(state: Pick<TimelineState, "series" | "planDraft">): CaptureSignal[] {
  return ramCaptureSignals(state.series.length > 0 ? state.series : state.planDraft);
}

export async function pinCursors(client: Client, state: TimelineState): Promise<void> {
  if (!state.previewRunId || client.channel !== "v2") return;
  const a = state.cursorA;
  const b = state.cursorB;
  if (a === null || b === null || a === b) return statusMessage(t("tl.preview.cursors"));
  try {
    await client.call("run.pin", {
      runId: state.previewRunId,
      timelineRelative: true,
      plannedStartNs: Math.round(Math.min(a, b) * 1e9),
      plannedEndNs: Math.round(Math.max(a, b) * 1e9),
    });
    statusMessage(t("tl.preview.pinned"));
  } catch (error) {
    statusMessage(String(error));
  }
}

export async function toggleRecord(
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
      const result = await stopRun(client, state.previewRunId);
      state.previewRunId = undefined;
      state.recordingStartedAt = null;
      hooks.syncRecordButton(false);
      hooks.stopFollowing();
      statusMessage(t("tl.rec.savedMsg", result));
      hooks.onRecordingStopped?.(result);
    } else {
      const run = await startRun(client, draftSignals(state), state.sampleRateHz, state.workspace);
      state.previewRunId = run.runId;
      state.recordingStartedAt = nowSeconds(state);
      state.recordingSamples = 0;
      state.recordingDropped = 0;
      state.followLive = true;
      state.clockPll.reset();
      hooks.syncFollowButton?.();
      hooks.syncRecordButton(true);
      statusMessage(run.notes || run.runId);
    }
    await hooks.loadSeries();
  } catch (error) {
    statusMessage(String(error));
  } finally {
    state.recordActionSeq++;
    state.previewBusy = false;
  }
}
