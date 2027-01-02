// Canonical wire constants and JSON-RPC/event DTOs mirrored from `crates/protocol/src/lib.rs`.
// Single TypeScript protocol SSOT; `vscode-ext/src/shared/protocol.ts` re-exports this file.

export const WIRE = {
  KIND_SAMPLES: 1,
  KIND_RTT: 2,
  KIND_EVENT: 3,
  KIND_QUERY: 4,
  KIND_QUERY_RAW: 5,
  KIND_QUERY_UNCHANGED: 6,
  KIND_SPECTRUM: 7,
  KIND_BYTES: 8,
  VERSION: 2,
  EVENT_HALTED: 1,
  EVENT_RESUMED: 2,
  EVENT_RESET: 3,
  EVENT_RELOAD: 4,
  EVENT_SAMPLING_CHANGED: 5,
  EVENT_FAULT: 6,
  EVENT_DISCONNECTED: 7,
} as const;

export interface HaltdDiagnostic {
  id: number;
  code: string;
  message: string;
  detail?: string;
  causes: string[];
  actions: string[];
}

/** Common fields from rtt.channels; clients may also consume stream counters. */
export interface RttChannelInfo {
  index: number;
  name: string;
  direction: string;
  size: number;
  decoder: string;
}

export function isActiveRttUpChannel(channel: RttChannelInfo): boolean {
  return channel.direction === "up" && channel.size > 0;
}

export interface SeriesInfo {
  seriesId: number;
  name: string;
  unit?: string | null;
  root: string;
  mode?: string;
  actualMode: string;
  rateHz: number;
  error: string | null;
  group: string | null;
  color: string | null;
}

export interface PresetSignal {
  kind: "expr" | "rtt";
  expr: string;
  mode: string;
  group: string | null;
  color: string | null;
  hidden: boolean;
}

export interface PresetTrack {
  autoY: boolean;
  yMin: number | null;
  yMax: number | null;
  heightPx: number | null;
  collapsed: boolean;
}

export interface TimelinePreset {
  name: string;
  updatedAt: string;
  rateHz: number | null;
  division: number | null;
  splitLanes: boolean;
  showBands: boolean;
  signals: PresetSignal[];
  tracks: Record<string, PresetTrack>;
}

export interface TimelinePresetFile {
  version: number;
  activePreset: string | null;
  presets: TimelinePreset[];
  sourcePath?: string | null;
}

export interface AppendSignalsReply {
  file: TimelinePresetFile;
  presetName: string;
  added: string[];
  skipped: string[];
}

export interface RemoveSignalReply {
  file: TimelinePresetFile;
  removed: boolean;
  presetName: string | null;
}

export interface DiscoveredElf {
  path: string;
  relPath: string;
  size: number;
  mtimeMs: number;
}

export interface ProjectSummary {
  ok: boolean;
  root: string;
  device: string | null;
  family: string | null;
  interface: string | null;
  speedKhz: number | null;
  speedAuto?: boolean;
  probeKind: string | null;
  probeSelector: string | null;
  serial: string | null;
  dll: string | null;
  elf: string | null;
  elfExists: boolean;
  elfMtimeMs?: number | null;
  svd: string | null;
  buildCommand: string | null;
  projectYaml: string | null;
  localYaml?: string | null;
  configSource: string | null;
  flash?: string | null;
  runToMain?: boolean | null;
  maskInterruptsOnStep?: boolean | null;
  vectorCatch?: boolean | null;
  freezeOnHalt: string[];
  activePreset: string | null;
  presetSignals: number;
  discoveredElfs?: DiscoveredElf[];
  provenance?: Record<string, string>;
}

export interface MemoryRegionDto {
  name: string;
  start: number;
  end: number;
  size: number;
  kind: "flash" | "ram" | "generic" | string;
}

export interface RegisterWriteDto {
  name: string;
  addr: number;
  set: number;
}

export interface FreezePeripheralDto {
  name: string;
  addr: number;
  bit: number;
}

export interface TargetOverlayDto {
  family: string;
  arch?: string;
  postConnect: RegisterWriteDto[];
  freeze: FreezePeripheralDto[];
}

export interface TargetDescription {
  ok: boolean;
  name: string;
  familyName: string;
  manufacturer: string;
  core: string;
  source: string;
  flashSize: number;
  ramSize: number;
  memoryRegions: MemoryRegionDto[];
  flashAlgorithms: string[];
  overlay: TargetOverlayDto | null;
}

export interface MemoryRegionUsage {
  name: string;
  kind: "flash" | "ram" | string;
  start: number;
  end: number;
  size: number;
  usedBytes: number;
  sections: string[];
}

export interface MemoryMapSection {
  name: string;
  address: string;
  rawAddress: number;
  lma: string | null;
  rawLma: number | null;
  size: number;
  region: string;
  kind: string;
  occupiesFlash: boolean;
  occupiesRam: boolean;
}

export interface MemoryMapSymbol {
  name: string;
  address: string;
  rawAddress: number;
  size: number;
  kind: "func" | "object" | string;
  region: string;
  memoryKind: "flash" | "ram" | string;
  file: string | null;
  line: number | null;
}

export interface ElfMemoryMap {
  ok?: boolean;
  elf?: string;
  device?: string | null;
  flashBytes: number;
  ramBytes: number;
  regions: MemoryRegionUsage[];
  sections: MemoryMapSection[];
  symbols: MemoryMapSymbol[];
}

export interface PathsInfo {
  cacheRoot: string | null;
  serveLog: string | null;
  recordingsDir: string | null;
}

export interface DeviceCatalogEntry {
  matchKind?: "all" | "exact" | "prefix" | "substring" | "package" | "package-substring" | "family";
  familyName?: string;
  sources?: string[];
  matchedPackage?: string;
  name: string;
  core: string;
  manufacturer: string;
  flashSize: number;
  ramSize: number;
  family?: string | null;
}

export interface SessionDisconnectedNotification {
  reason: string;
}

export interface SymbolCompleteItem {
  name: string;
  type: string;
  address: string;
}

export interface SymbolResolveReply {
  resolved: string;
  matched: boolean;
  address: string | null;
  type: string | null;
}

import type { WatchFeedback } from "./watchClient";
export interface WatchInfo extends WatchFeedback {
  id: number;
  parent: number | null;
  name: string;
  expr: string;
  type: string;
  expandable: boolean;
  writable: boolean;
  rateHz: number;
  value: string;
  error: string | null;
  plottable: boolean;
  address: string | null;
  bitRange: string | null;
  size: number | null;
  rawHex: string | null;
  scalarKind: "bool" | "float" | "signed" | "unsigned" | "enum" | "pointer" | null;
}

export interface WatchValue extends WatchFeedback {
  writable?: boolean;
  id: number;
  value: string;
  rawHex: string | null;
  address: string | null;
  error: string | null;
}

export type DaemonChannel = "v2";

export interface DaemonIdentity {
  product: string;
  channel: DaemonChannel;
  version: string;
  protocolVersion: number;
  buildId: string;
  pid: number;
  httpPort: number;
  dapPort: number;
  ready: boolean;
}

/** Negotiate once per connection. Never infer hardware authority from the port. */
export async function readDaemonIdentity(url: string): Promise<DaemonIdentity> {
  const options = { cache: "no-store" as const, signal: AbortSignal.timeout(2500) };
  const response = await fetch(url, options);
  if (!response.ok) {
    throw new Error(
      response.status === 404
        ? "Haltd daemon is an older version without /api/identity; stop the old daemon and retry"
        : `Haltd identity: HTTP ${response.status}`,
    );
  }
  const identity = (await response.json()) as Partial<DaemonIdentity>;
  if (identity.product !== "haltd") {
    throw new Error("Invalid Haltd daemon identity");
  }
  const pid = Number(identity.pid ?? 0);
  const buildId = String(identity.buildId ?? "");
  if (identity.channel !== "v2") {
    const pidSuffix = pid > 0 ? ` (PID ${pid})` : "";
    throw new Error(
      `Haltd daemon channel "${identity.channel ?? "unknown"}"${pidSuffix} is incompatible with expected channel "v2"; stop the old daemon and retry`,
    );
  }
  if (identity.protocolVersion !== 2) {
    const pidSuffix = pid > 0 ? ` (PID ${pid}, build ${buildId || "unknown"})` : "";
    throw new Error(
      `Running Haltd daemon protocol v${identity.protocolVersion ?? 0}${pidSuffix} is incompatible with expected protocol v2; stop the old daemon and retry`,
    );
  }
  return {
    product: identity.product,
    channel: identity.channel,
    version: String(identity.version ?? ""),
    protocolVersion: Number(identity.protocolVersion ?? 0),
    buildId,
    pid,
    httpPort: Number(identity.httpPort ?? 0),
    dapPort: Number(identity.dapPort ?? 0),
    ready: Boolean(identity.ready),
  };
}

export async function readDaemonChannel(url: string): Promise<DaemonChannel> {
  return (await readDaemonIdentity(url)).channel;
}

export interface OperatorBinding {
  sessionId: string;
  generation: number;
  firmwareDigest: string;
}

export interface BrokerStatus {
  target?: { firmwareDigest: string };
  sessionId: string;
  generation: number;
  owner: { id: string; role: string } | null;
  phaseDetail: { kind: string; flashBlocked?: boolean; reason?: string };
  pendingParams?: {
    ticket: number;
    granteeId: string;
    symbol: string;
    typeName?: string;
    value: number;
    addr: string;
    sizeBytes: number;
  }[];
  pendingActions?: {
    ticket: number;
    kind: "flash" | "break_at" | "read.fault" | "read.tasks" | "read.stackDump";
    requester: { id: string; role: string };
    reason: string;
    elf?: string | null;
    halt?: boolean;
    target?: string;
    timeoutMs?: number;
    locals?: boolean;
    backtrace?: boolean;
    resume?: boolean;
  }[];
  activeGrants?: {
    grantId: number;
    symbol: string;
    grantee: { id: string; role: string };
    addr: string;
    sizeBytes: number;
    minValue: number;
    maxValue: number;
    version: number;
    expiresAtNs: number;
  }[];
  pendingApprovals: {
    approvalId: number;
    requester: { id: string; role: string };
    intent: "halt" | "go" | "reset_halt" | "reset_run";
    expiresAtNs?: number;
  }[];
  pendingToolApprovals?: {
    approvalId: number;
    toolId: string;
    symbol: string;
    typeName: string;
    addr: string;
    sizeBytes: number;
    minValue: number;
    maxValue: number;
    maxSteps: number;
    safeRestoreValue: number | null;
    requester: { id: string; role: string };
    reason: string;
    expiresAtNs: number;
  }[];
  activeTool?: {
    opSequence: number;
    approvalId: number;
    toolId: string;
    symbol: string;
    addr: string;
    stepsExecuted: number;
    maxSteps: number;
    mutationsStarted: number;
    cancelled: boolean;
    expiresAtNs: number;
  } | null;
  syncNotifications: { approvalId: number | null }[];
}

export interface BrokerMessageEntry {
  seq: number;
  requestId: number;
  requester: { id: string; role: string };
  sessionId: string;
  generation: number;
  firmwareDigest: string;
  operation: string;
  reason: string;
  atNs: number;
  outcome: {
    kind: string;
    code?: string;
    detail?: string;
    reason?: string;
    symbol?: string;
    value?: number;
    approvalId?: number;
    grantId?: number;
    intent?: { kind: string; halt?: boolean };
  };
}

export interface BrokerMessagesReply {
  latestSeq: number;
  messages: BrokerMessageEntry[];
}

export interface RunEntry {
  runId: string;
  dir: string;
  modifiedUnixMs: number | null;
}
