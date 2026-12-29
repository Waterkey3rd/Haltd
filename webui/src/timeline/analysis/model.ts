import type { Client } from "../../client";

export interface FrameTable {
  id: string;
  name: string;
  columns: string[];
  rows: { tNs: number; tRelNs?: number; cells: Record<string, unknown> }[];
}
export interface Trace {
  id: string;
  name: string;
  unit?: string | null;
  points: {
    tNs: number;
    tRelNs?: number;
    value: number | null;
    clockEpoch: number;
    invalid?: boolean;
    tentative?: boolean;
  }[];
}
export interface Interval {
  id: string;
  startNs: number;
  endNs: number;
  startRelNs?: number;
  endRelNs?: number;
  label: string;
  detail: string;
  severity: string;
}
export interface OperatorResult {
  cacheHit: boolean;
  originNs?: number;
  derived: {
    runId: string;
    waveforms: Trace[];
    tables: FrameTable[];
    spans: Interval[];
    diagnostics: {
      tNs?: number | null;
      tRelNs?: number | null;
      id: string;
      title: string;
      summary: string;
      severity: string;
      metrics?: Record<string, unknown>;
      evidence?: unknown[];
      note: string;
    }[];
    warnings: string[];
  };
}
export interface DiffResult {
  status:
    | {
        status: "rejected";
        reason: {
          kind: string;
          detail?: string;
          signal?: string;
          leftUnit?: string;
          rightUnit?: string;
        };
      }
    | { status: "compared" };
  signals: {
    signal: string;
    unit: string | null;
    comparedPoints: number;
    unmatchedPoints: number;
    maxAbsDelta: number;
    rmsDelta: number;
    meanDelta: number;
  }[];
  warnings: string[];
  correlationNotCausation: boolean;
  note: string;
}
type Input = Record<string, string>;
function required(data: Input, key: string) {
  const value = data[key]?.trim();
  if (!value) throw new Error(`${key}: required`);
  return value;
}
function numeric(data: Input, key: string) {
  const value = Number(required(data, key));
  if (!Number.isFinite(value)) throw new Error(`${key}: invalid number`);
  return value;
}
export function anchor(data: Input) {
  const kind = required(data, "anchor");
  switch (kind) {
    case "faultCard":
      return { kind, ...(data.exception ? { exception: numeric(data, "exception") } : {}) };
    case "boundary":
      return { kind, boundary: required(data, "boundary") };
    case "thresholdCrossing":
      return {
        kind,
        signal: required(data, "signal"),
        threshold: numeric(data, "threshold"),
        rising: data.edge === "rising",
      };
    case "explicitTimestamp": {
      const leftTNs = required(data, "leftTNs"),
        rightTNs = required(data, "rightTNs");
      if (![leftTNs, rightTNs].every((t) => /^-?\d+$/.test(t)))
        throw new Error("Invalid timestamp (ns)");
      return { kind, leftTNs, rightTNs, rationale: required(data, "rationale") };
    }
    default:
      throw new Error("Unknown anchor");
  }
}

export async function analyze(client: Pick<Client, "call">, data: Input) {
  const runDir = required(data, "runDir");
  const toleranceNs = Math.round(numeric(data, "toleranceMs") * 1e6);
  if (!Number.isSafeInteger(toleranceNs) || toleranceNs < 0) throw new Error("Invalid tolerance");
  if (data.mode === "diff") {
    const rightRunDir = required(data, "rightRunDir");
    return client.call<DiffResult>("analyze.diff", {
      leftRunDir: runDir,
      rightRunDir,
      request: {
        anchor: anchor(data),
        signals:
          data.signals
            ?.split(",")
            .map((s) => s.trim())
            .filter(Boolean) ?? [],
        toleranceNs,
      },
    });
  }
  const config = JSON.parse(data.config || "{}");
  if (!config || Array.isArray(config) || typeof config !== "object")
    throw new Error("Expected a JSON object");
  const decoder = required(data, "decoder");
  const channelRaw = data.channel?.trim();
  const channel =
    channelRaw !== undefined && channelRaw !== "" && /^\d+$/.test(channelRaw)
      ? Number(channelRaw)
      : undefined;
  const selection =
    decoder === "python"
      ? { pythonManifestPath: required(data, "manifest") }
      : decoder.startsWith("plugin:")
        ? {
            pluginId: decoder.slice("plugin:".length),
            ...(channel !== undefined ? { channel } : {}),
          }
        : { builtin: decoder };
  const alignment = data.alignSignal?.trim()
    ? {
        alignSignal: data.alignSignal.trim(),
        decodedWaveform: required(data, "decodedWaveform"),
        threshold: numeric(data, "threshold"),
        toleranceNs,
      }
    : {};
  return client.call<OperatorResult>("analyze.operator", {
    runDir,
    ...selection,
    ...alignment,
    config,
    recompute: data.recompute === "on",
  });
}
