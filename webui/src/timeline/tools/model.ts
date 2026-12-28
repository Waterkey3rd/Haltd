import type { Client } from "../../client";
import type { PreviewStatus } from "../../protocol";

export interface ToolCapabilityEntry {
  id: string;
  tier: "observe" | "paramTune" | "exclusive";
  scope: string;
  requiresControllerApproval: boolean;
  maxTtlMs: number;
  forbiddenTargets: string[];
}

export interface ToolManifestDto {
  schemaVersion: number;
  toolId: string;
  version: string;
  title: string;
  summary: string;
  rawMemoryWriteDisabled: boolean;
  controllerBypassDisabled: boolean;
  capabilities: ToolCapabilityEntry[];
  nonGuarantees: string[];
}

export interface ToolManifestReply {
  manifest: ToolManifestDto;
  helpText: string;
  helpVerified: boolean;
}

export interface ToolOutcomeDto {
  kind: string;
  approvalId?: number;
  opSequence?: number;
  toolId?: string;
  expiresAtNs?: number;
  stepIndex?: number;
  value?: number;
  stepsExecuted?: number;
  mutationsStarted?: boolean;
  alreadyStartedActionsNotUndone?: boolean;
  restoredSafeValue?: number | null;
  code?: string;
  detail?: string;
  reason?: string;
}

export interface ToolFeedbackDto {
  requestId: number;
  sessionId: string;
  generation: number;
  firmwareDigest?: string;
  nextStep: string;
  outcome: ToolOutcomeDto;
}

export interface ResolvedToolTarget {
  symbol: string;
  addr: string;
  sizeBytes: 4 | 8;
  typeName: "f32" | "f64";
  sessionId: string;
  generation: number;
  device: string;
  firmwareDigest: string;
}

export interface ToolSweepDraft {
  symbol: string;
  minValue: number;
  maxValue: number;
  maxSteps: number;
  minIntervalMs: number;
  ttlSec: number;
  safeRestoreValue: number | null;
  reason: string;
}

type Rpc = Pick<Client, "call">;
type StatusWithTarget = PreviewStatus & { target: { device: string; firmwareDigest: string } };
interface InspectReply {
  firmwareDigest: string;
  node: {
    expr: string;
    rawAddress: number | null;
    size: number | null;
    scalarKind: string | null;
    bitRange: string | null;
  };
}

const CLIENT_ID = "webui-tool";

export async function loadOfficialToolManifest(
  client: Rpc,
  toolId = "official.safe_param_sweep",
): Promise<ToolManifestReply> {
  return client.call<ToolManifestReply>("preview.tool.manifest", { toolId });
}

export function parseSweepDraft(raw: Record<string, string>): ToolSweepDraft {
  const symbol = raw.symbol?.trim() ?? "";
  if (!symbol || /^0x[0-9a-f]+$/i.test(symbol)) {
    throw new Error("A fixed ELF symbol name is required (raw hex addresses are forbidden)");
  }
  const num = (key: string): number => {
    const val = Number(raw[key]?.trim());
    if (!Number.isFinite(val)) throw new Error(`${key}: finite number required`);
    return val;
  };
  const minValue = num("minValue");
  const maxValue = num("maxValue");
  if (minValue > maxValue) throw new Error("minValue must be <= maxValue");
  const maxSteps = Math.floor(num("maxSteps"));
  if (maxSteps < 1 || maxSteps > 1000) throw new Error("maxSteps must be in 1..1000");
  const minIntervalMs = num("minIntervalMs");
  if (minIntervalMs < 0) throw new Error("minIntervalMs must be >= 0");
  const ttlSec = num("ttlSec");
  if (ttlSec <= 0 || ttlSec > 300) throw new Error("ttlSec must be in (0, 300]");
  const restoreRaw = raw.safeRestoreValue?.trim() ?? "";
  let safeRestoreValue: number | null = null;
  if (restoreRaw !== "") {
    safeRestoreValue = Number(restoreRaw);
    if (!Number.isFinite(safeRestoreValue)) throw new Error("safeRestoreValue: invalid number");
    if (safeRestoreValue < minValue || safeRestoreValue > maxValue) {
      throw new Error("safeRestoreValue must lie within [minValue, maxValue]");
    }
  }
  return {
    symbol,
    minValue,
    maxValue,
    maxSteps,
    minIntervalMs,
    ttlSec,
    safeRestoreValue,
    reason: raw.reason?.trim() || "WebUI controlled parameter sweep",
  };
}

export async function resolveFixedRamScalar(
  client: Rpc,
  symbol: string,
): Promise<ResolvedToolTarget> {
  const status = await client.call<StatusWithTarget>("preview.status");
  if (status.phaseDetail.kind === "recovery_required") {
    throw new Error(status.phaseDetail.reason ?? "Recovery required before starting tool");
  }
  const { node, firmwareDigest } = await client.call<InspectReply>("symbols.inspect", {
    expr: symbol,
    depth: 0,
  });
  if (firmwareDigest !== status.target.firmwareDigest) {
    throw new Error("Stale firmware symbol binding; reload symbols first");
  }
  const { rawAddress, size, scalarKind, bitRange } = node;
  if (
    rawAddress === null ||
    bitRange !== null ||
    scalarKind !== "float" ||
    (size !== 4 && size !== 8) ||
    rawAddress % size !== 0
  ) {
    throw new Error("Only aligned fixed plain-RAM f32/f64 symbols are eligible");
  }
  return {
    symbol: node.expr,
    addr: `0x${rawAddress.toString(16).padStart(8, "0")}`,
    sizeBytes: size,
    typeName: size === 4 ? "f32" : "f64",
    sessionId: status.sessionId,
    generation: status.generation,
    device: status.target.device,
    firmwareDigest,
  };
}

export async function requestToolSweep(
  client: Rpc,
  target: ResolvedToolTarget,
  draft: ToolSweepDraft,
  toolId = "official.safe_param_sweep",
): Promise<ToolFeedbackDto> {
  return client.call<ToolFeedbackDto>("preview.tool.request", {
    _clientId: CLIENT_ID,
    _clientRole: "webui",
    sessionId: target.sessionId,
    generation: target.generation,
    toolId,
    symbol: target.symbol,
    typeName: target.typeName,
    placeKind: "fixed_plain_ram",
    addr: target.addr,
    sizeBytes: target.sizeBytes,
    minValue: draft.minValue,
    maxValue: draft.maxValue,
    minIntervalNs: Math.round(draft.minIntervalMs * 1e6),
    maxSteps: draft.maxSteps,
    ttlNs: Math.round(draft.ttlSec * 1e9),
    safeRestoreValue: draft.safeRestoreValue,
    reason: draft.reason,
  });
}

export async function decideToolSweep(
  client: Rpc,
  approvalId: number,
  approve: boolean,
  reason?: string,
): Promise<ToolFeedbackDto> {
  return client.call<ToolFeedbackDto>("preview.tool.decide", {
    _clientId: CLIENT_ID,
    _clientRole: "webui",
    approvalId,
    approve,
    ...(reason ? { reason } : {}),
  });
}

export async function stepToolSweep(
  client: Rpc,
  target: Pick<ResolvedToolTarget, "sessionId" | "generation">,
  opSequence: number,
  value: number,
): Promise<ToolFeedbackDto> {
  if (!Number.isFinite(value)) throw new Error("Step value must be finite");
  return client.call<ToolFeedbackDto>("preview.tool.step", {
    _clientId: CLIENT_ID,
    _clientRole: "webui",
    sessionId: target.sessionId,
    generation: target.generation,
    opSequence,
    value,
    reason: "WebUI controlled sweep step",
  });
}

export async function cancelToolSweep(
  client: Rpc,
  target: Pick<ResolvedToolTarget, "sessionId" | "generation">,
  opSequence: number,
  reason = "Out-of-band operator cancel from WebUI",
): Promise<ToolFeedbackDto> {
  return client.call<ToolFeedbackDto>("preview.tool.cancel", {
    _clientId: CLIENT_ID,
    _clientRole: "webui",
    sessionId: target.sessionId,
    generation: target.generation,
    opSequence,
    reason,
  });
}

export async function finishToolSweep(
  client: Rpc,
  target: Pick<ResolvedToolTarget, "sessionId" | "generation">,
  opSequence: number,
  restoreSafeValue: boolean,
): Promise<ToolFeedbackDto> {
  return client.call<ToolFeedbackDto>("preview.tool.finish", {
    _clientId: CLIENT_ID,
    _clientRole: "webui",
    sessionId: target.sessionId,
    generation: target.generation,
    opSequence,
    restoreSafeValue,
  });
}

export async function processExitToolSweep(
  client: Rpc,
  target: Pick<ResolvedToolTarget, "sessionId" | "generation">,
  opSequence: number,
  detail = "WebUI tool dialog closed before finish",
): Promise<ToolFeedbackDto> {
  return client.call<ToolFeedbackDto>("preview.tool.processExit", {
    _clientId: CLIENT_ID,
    _clientRole: "webui",
    sessionId: target.sessionId,
    generation: target.generation,
    opSequence,
    detail,
  });
}
