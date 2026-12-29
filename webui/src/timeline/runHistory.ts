import type { Client } from "../client";
import { t } from "../i18n";
import type { OperatorResult } from "./analysis/model";

export interface RunEntry {
  runId: string;
  dir: string;
  modifiedUnixMs: number | null;
}

interface Summary {
  runId: string;
  completeness: { status: string };
  totalSamples: number;
  sources: { id: number; name: string; samples: number; recorderDropped: number }[];
}

interface Sample {
  sourceSeq: number;
  hostCaptureNs: number;
  value: number | string;
}
interface Snapshot {
  runId: string;
  batches: { sourceId: number; samples: Sample[] }[];
}

// The snapshot RPC materializes the entire Run as JSON. Keep large archives
// summary-only until a bounded, windowed reader is available.
const MAX_SNAPSHOT_POINTS = 50000;
export async function readHistory(client: Pick<Client, "call">, dir: string) {
  const summary = await client.call<Summary>("run.summary", { dir });
  if (summary.totalSamples > MAX_SNAPSHOT_POINTS) return { summary };
  const { viewId } = await client.call<{ viewId: number }>("view.open", { dir });
  try {
    const snapshot = await client.call<Snapshot>("view.snapshot", { viewId });
    if (snapshot.runId !== summary.runId) throw new Error("Run changed during playback");
    return { summary, snapshot };
  } finally {
    await client.call("view.close", { viewId });
  }
}

function wave(samples: Sample[]) {
  const canvas = document.createElement("canvas");
  canvas.width = 1200;
  canvas.height = 120;
  const ctx = canvas.getContext("2d");
  if (!ctx) return canvas;
  const values = samples.flatMap((s) => (typeof s.value === "number" ? [s.value] : []));
  const lo = Math.min(...values),
    hi = Math.max(...values);
  const start = samples[0].hostCaptureNs;
  const span = Math.max(1, samples[samples.length - 1].hostCaptureNs - start);
  ctx.strokeStyle = getComputedStyle(document.body).getPropertyValue("--accent").trim();
  ctx.lineWidth = 2;
  let previous: Sample | undefined;
  for (const s of samples) {
    if (typeof s.value !== "number") {
      previous = undefined;
      continue;
    }
    const x = ((s.hostCaptureNs - start) / span) * 1196 + 2;
    const y = lo === hi ? 60 : 112 - (104 * (s.value - lo)) / (hi - lo);
    if (previous && previous.sourceSeq + 1 === s.sourceSeq) ctx.lineTo(x, y);
    else ctx.moveTo(x, y);
    previous = s;
  }
  ctx.stroke();
  canvas.title = `${lo} … ${hi} · ${(span / 1e9).toFixed(3)} s`;
  return canvas;
}

/** Render a local copy. Never retarget the live Timeline or another window. */
export async function showHistory(
  client: Client,
  dir: string,
  runs: RunEntry[] = [],
  onMountDerived?: (result: OperatorResult) => void,
) {
  const { summary, snapshot } = await readHistory(client, dir);
  const dialog = document.createElement("dialog");
  dialog.className = "preview-history";
  const close = document.createElement("button");
  close.textContent = t("tl.rec.backToLive");
  close.onclick = () => dialog.close();
  dialog.onclose = () => dialog.remove();
  const heading = document.createElement("h3");
  heading.textContent = t("tl.rec.loadedPlayback", {
    label: summary.runId,
    samples: summary.totalSamples,
  });
  const analyze = document.createElement("button");
  analyze.textContent = t("tl.preview.analysis");
  analyze.onclick = async () => {
    const { showAnalysis } = await import("./analysis/Panel");
    dialog.close();
    showAnalysis(client, runs, dir, onMountDerived);
  };
  const bundleBtn = document.createElement("button");
  bundleBtn.textContent = t("tl.preview.bundle");
  bundleBtn.onclick = async () => {
    const { showBundleCompat } = await import("./bundle/Panel");
    dialog.close();
    showBundleCompat(client, runs, dir);
  };
  dialog.append(
    close,
    analyze,
    bundleBtn,
    heading,
    document.createTextNode(summary.completeness.status),
  );
  if (!snapshot)
    dialog.append(
      document.createTextNode(" · " + t("tl.preview.summaryOnly", { limit: MAX_SNAPSHOT_POINTS })),
    );
  const bySource = new Map<number, Sample[]>();
  for (const { sourceId, samples } of snapshot?.batches ?? []) {
    const bucket = bySource.get(sourceId) ?? [];
    bucket.push(...samples);
    bySource.set(sourceId, bucket);
  }
  for (const source of summary.sources) {
    const label = document.createElement("p");
    label.textContent = `${source.name} · ${source.samples} pts · ${source.recorderDropped} drop`;
    dialog.append(label);
    const samples = bySource.get(source.id);
    if (samples && samples.length > 1) dialog.append(wave(samples));
  }
  document.body.append(dialog);
  dialog.showModal();
}
