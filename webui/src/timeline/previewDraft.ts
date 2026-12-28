import type { Client, SeriesInfo } from "../client";
import { t } from "../i18n";
import {
  admitPreviewPlan,
  type CaptureSignal,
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

/** A draft belongs to this window. Only Record may install it on the shared sampler. */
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
    const plan = items.length && rateHz ? await admitPreviewPlan(client, items, rateHz) : null;
    if (state.previewRunId || client.channel !== "preview") throw new Error(t("tl.preview.busy"));
    const series = items.map((item, i) => ({
      seriesId: -(i + 1),
      name: item.expr,
      root: item.expr,
      mode: item.mode ?? "auto",
      actualMode: "none",
      rateHz: plan?.signals[i]?.actualRateHz ?? 0,
      error: null,
      group: item.group ?? null,
      color: item.color ?? null,
    }));
    state.previewDraft = series;
    state.sampleRateHz = rateHz;
    previewMessage(
      plan ? [t("tl.preview.ready"), planNotes(plan)].filter(Boolean).join(" · ") : "",
    );
    return series;
  } finally {
    state.previewBusy = false;
  }
}

export function draftSignals(state: TimelineState): CaptureSignal[] {
  return (state.previewDraft ?? []).map(({ name, mode, group, color }) => ({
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
