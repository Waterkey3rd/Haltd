/** Preview-only data contract shared by Timeline and the extension. */
type Rpc = { call<T>(method: string, params?: object): Promise<T> };
export interface CaptureSignal {
  expr: string;
  mode?: string;
  group?: string | null;
  color?: string | null;
}
interface Plan {
  signals: { expr: string; actualRateHz: number; downgradeReason?: string | null }[];
}
type Admission =
  | { status: "admitted"; plan: Plan }
  | { status: "rejected"; reasons: { code: string; signal?: string; reason?: string }[] };
export interface PreviewSummary {
  totalSamples: number;
  sources: { recorderDropped: number }[];
}
export interface PreviewRun {
  runId: string;
  dir: string;
}
export interface PreviewRunStatus {
  active: boolean;
  runId: string | null;
  dir: string | null;
  summary: PreviewSummary | null;
}

export async function admitPreviewPlan(client: Rpc, items: CaptureSignal[], rateHz: number) {
  if (!items.length || rateHz <= 0) throw new Error("Select signals and a non-zero rate");
  if (items.some((s) => s.mode === "rtt")) {
    throw new Error("RTT signals require a raw RTT channel, not a RAM expression");
  }
  const pollOnly = items.some((s) => s.mode === "poll");
  if (pollOnly && items.some((s) => s.mode === "hss")) {
    throw new Error("Cannot combine explicit Poll and HSS in one preview plan");
  }
  const result = await client.call<Admission>("preview.plan.admit", {
    pollOnly,
    plan: {
      signals: items.map(({ expr, mode }, i) => ({
        id: i + 1,
        name: expr,
        expr,
        rateHz,
        priority: 0,
        constraint: {
          allowRateDowngrade: true,
          allowPollFallback: mode !== "hss",
          noImplicitHalt: true,
        },
      })),
      rttChannels: [],
      storageBudget: { onFull: "stopRecording" },
    },
  });
  if (result.status === "rejected") {
    throw new Error(
      result.reasons.map((r) => [r.signal, r.code, r.reason].filter(Boolean).join(": ")).join("; "),
    );
  }
  return result.plan;
}

export function planNotes(plan: Plan): string {
  return [...new Set(plan.signals.map((s) => s.downgradeReason).filter(Boolean))].join("; ");
}

export async function startPreviewRun(
  client: Rpc,
  signals: CaptureSignal[],
  rateHz: number,
  workspace?: string | null,
) {
  // Always re-admit after editing: a reload may have changed the ELF or the probe.
  const resolvedPlan = await admitPreviewPlan(client, signals, rateHz);
  const run = await client.call<PreviewRun>("preview.run.start", {
    ...(workspace ? { workspace } : {}),
    attachLive: true,
    resolvedPlan,
  });
  return { ...run, notes: planNotes(resolvedPlan) };
}

export async function stopPreviewRun(client: Rpc, runId: string) {
  const { dir, summary } = await client.call<{ dir: string; summary: PreviewSummary }>(
    "preview.run.stop",
    { runId },
  );
  return {
    path: dir,
    samples: summary.totalSamples,
    dropped: summary.sources.reduce((n, s) => n + s.recorderDropped, 0),
  };
}
