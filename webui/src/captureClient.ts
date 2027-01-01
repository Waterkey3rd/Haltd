import {
  type AppendSignalsReply,
  isActiveRttUpChannel,
  type PresetSignal,
  type RttChannelInfo,
  type SeriesInfo,
} from "./protocol";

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
export interface RunSummary {
  totalSamples: number;
  sources: { recorderDropped: number }[];
}
export interface ActiveRun {
  runId: string;
  dir: string;
}
export interface RunStatus {
  active: boolean;
  runId: string | null;
  dir: string | null;
  summary: RunSummary | null;
}
export interface AppliedPlan {
  series: SeriesInfo[];
  rate: { rateHz: number; maxHz: number };
  notes: string;
}

function buildSignalMeta(signals: CaptureSignal[]) {
  return signals
    .filter((s) => Boolean(s.group) || Boolean(s.color))
    .map(({ expr, group, color }) => ({
      expr,
      ...(group ? { group } : {}),
      ...(color ? { color } : {}),
    }));
}

export async function expandExpr(client: Rpc, expr: string): Promise<string[]> {
  try {
    const inspected = await client.call<{ leaves?: Array<{ expr: string }> }>("symbols.inspect", {
      expr,
      depth: 2,
    });
    const leaves = (inspected.leaves ?? []).map((leaf) => leaf.expr).filter(Boolean);
    if (leaves.length > 0) {
      return [...new Set(leaves)];
    }
  } catch {
    // Fall back to the raw expression so admission reports the canonical error.
  }
  return [expr];
}

type RttIntent = { channel: number; name: string; expectedBytesPerSec: number };

async function liveRttChannels(client: Rpc): Promise<RttIntent[]> {
  const { channels } = await client.call<{ channels: RttChannelInfo[] }>("rtt.channels");
  return channels
    .filter(isActiveRttUpChannel)
    .map((c) => ({ channel: c.index, name: c.name, expectedBytesPerSec: 0 }));
}

export async function admitPlan(
  client: Rpc,
  items: CaptureSignal[],
  rateHz: number,
  rttChannels: RttIntent[] = [],
) {
  if ((!items.length && !rttChannels.length) || rateHz <= 0)
    throw new Error("Select signals and a non-zero rate");
  if (items.some((s) => s.mode === "rtt")) {
    throw new Error("RTT signals require a raw RTT channel, not a RAM expression");
  }
  const pollOnly = items.some((s) => s.mode === "poll");
  if (pollOnly && items.some((s) => s.mode === "hss")) {
    throw new Error("Cannot combine explicit Poll and HSS in one preview plan");
  }
  const result = await client.call<Admission>("plan.admit", {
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
      rttChannels,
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

export async function applyPlan(
  client: Rpc,
  signals: CaptureSignal[],
  rateHz: number,
): Promise<AppliedPlan> {
  const resolvedPlan = await admitPlan(client, signals, rateHz);
  const signalMeta = buildSignalMeta(signals);
  const reply = await client.call<{
    series: SeriesInfo[];
    rate: { rateHz: number; maxHz: number };
  }>("plan.apply", {
    resolvedPlan,
    ...(signalMeta.length ? { signalMeta } : {}),
  });
  return { ...reply, notes: planNotes(resolvedPlan) };
}

/** Both requested and actual RTT plots belong to the host, never the RAM plan. */
export function ramCaptureSignals(
  series: readonly SeriesInfo[] | null | undefined,
): CaptureSignal[] {
  return (series ?? [])
    .filter((s) => s.mode !== "rtt" && s.actualMode !== "rtt")
    .map(({ name, mode, group, color }) => ({ expr: name, mode, group, color }));
}

export async function appendSignals(client: Rpc, rawExprs: string[]) {
  const expanded: string[] = [];
  for (const expr of rawExprs) {
    expanded.push(...(await expandExpr(client, expr)));
  }
  const exprs = [...new Set(expanded)];
  if (exprs.length === 0) return { exprs, applied: null };
  const [live, rate] = await Promise.all([
    client.call<{ series?: SeriesInfo[] }>("timeline.list").catch(() => ({ series: [] })),
    client.call<{ rateHz?: number }>("timeline.rate").catch(() => ({ rateHz: 1000 })),
  ]);
  const existing = ramCaptureSignals(live.series);
  const merged = [
    ...existing.filter((s) => !exprs.includes(s.expr)),
    ...exprs.map((expr) => ({ expr, mode: "auto" })),
  ];
  const applied = await applyPlan(
    client,
    merged,
    rate.rateHz && rate.rateHz > 0 ? rate.rateHz : 1000,
  );
  return { exprs, applied };
}

/** Keep the active capture and the saved preset in sync across editor hosts. */
export async function appendEditorSignals(
  client: Rpc,
  exprs: string[],
  workspace?: string | null,
  live = true,
) {
  const list = live ? (await appendSignals(client, exprs)).exprs : exprs;
  return client.call<AppendSignalsReply>("timeline.presets.appendSignals", {
    ...(workspace ? { workspace } : {}),
    exprs: list,
  });
}

type RttPlot = PresetSignal & { kind: "rtt"; mode: "rtt" };

/** Either RTT marker excludes a preset entry from RAM, even if the other disagrees. */
export function splitPresetSignals(signals: readonly PresetSignal[]) {
  const ram: PresetSignal[] = [];
  const rtt: RttPlot[] = [];
  for (const signal of signals) {
    if (signal.kind === "rtt" || signal.mode === "rtt") {
      rtt.push({ ...signal, kind: "rtt", mode: "rtt" });
    } else {
      ram.push(signal);
    }
  }
  return { ram, rtt };
}

export async function applyRttPlots(client: Rpc, plots: readonly RttPlot[], replace: boolean) {
  if (replace) {
    const { signals: current } = await client.call<{
      signals: { name: string; seriesId: number | null }[];
    }>("rtt.signals");
    for (const { name, seriesId } of current) {
      if (seriesId !== null && !plots.some((s) => s.expr === name)) {
        await client.call("rtt.unplot", { seriesId });
      }
    }
  }
  for (const { expr, group, color } of plots) {
    await client.call("rtt.plot", { rttSignal: expr, group, color });
  }
}

export async function clearPlan(client: Rpc, clearRtt = false) {
  return client.call<{ series: SeriesInfo[]; rate: { rateHz: number; maxHz: number } }>(
    "plan.apply",
    { clear: true, ...(clearRtt ? { clearRtt } : {}) },
  );
}

export async function pausePlan(client: Rpc) {
  return client.call<{ series: SeriesInfo[]; rate: { rateHz: number; maxHz: number } }>(
    "plan.apply",
    { rateHz: 0 },
  );
}

export async function startRun(
  client: Rpc,
  signals: CaptureSignal[],
  rateHz: number,
  workspace?: string | null,
) {
  // RTT-only capture still needs a real, admitted native up-channel.
  const channels = signals.length ? [] : await liveRttChannels(client);
  const resolvedPlan = await admitPlan(client, signals, rateHz, channels);
  const signalMeta = buildSignalMeta(signals);
  const run = await client.call<ActiveRun>("run.start", {
    ...(workspace ? { workspace } : {}),
    attachLive: true,
    resolvedPlan,
    ...(signalMeta.length ? { signalMeta } : {}),
  });
  return { ...run, notes: planNotes(resolvedPlan) };
}

export async function stopRun(client: Rpc, runId: string) {
  const { dir, summary } = await client.call<{ dir: string; summary: RunSummary }>("run.stop", {
    runId,
  });
  return {
    path: dir,
    samples: summary.totalSamples,
    dropped: summary.sources.reduce((n, s) => n + s.recorderDropped, 0),
  };
}
