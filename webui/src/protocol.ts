// Canonical wire constants and JSON-RPC/event DTOs mirrored from `crates/protocol/src/lib.rs`.
// Single TypeScript protocol SSOT; `vscode-ext/src/shared/protocol.ts` re-exports this file.

export const WIRE = {
  KIND_SAMPLES: 1,
  KIND_RTT: 2,
  KIND_EVENT: 3,
  KIND_QUERY: 4,
  KIND_QUERY_RAW: 5,
  KIND_QUERY_UNCHANGED: 6,
  VERSION: 1,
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

export interface ProjectSummary {
  ok: boolean;
  root: string;
  device: string | null;
  family: string | null;
  interface: string | null;
  speedKhz: number | null;
  probeKind: string | null;
  probeSelector: string | null;
  serial: string | null;
  dll: string | null;
  elf: string | null;
  elfExists: boolean;
  svd: string | null;
  buildCommand: string | null;
  projectYaml: string | null;
  configSource: string | null;
  freezeOnHalt: string[];
  activePreset: string | null;
  presetSignals: number;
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

export interface RecordingStateNotification {
  active: boolean;
  path: string | null;
  startedNs: number | null;
  samples: number;
  dropped: number;
  lastRecordingPath: string | null;
}

export interface RollingStatusDto {
  active: boolean;
  dir: string;
  segments: number;
  spanSecs: number;
  totalBytes: number;
  retentionSecs: number;
  samples: number;
  status: string;
}

export interface PlaybackMetaDto {
  id: string;
  label: string;
  kind: "rolling" | "saved";
  path: string;
  status: string;
  recovered: boolean;
  droppedTailBytes: number;
  tMinNs: number | null;
  tMaxNs: number | null;
  samples: number;
  bytes: number;
  segments: number;
}

export interface RecordingItemDto {
  id: string;
  label: string;
  kind: "rolling" | "saved";
  path: string;
  status: string;
  recovered: boolean;
  spanSecs: number;
  samples: number;
  bytes: number;
  segments: number;
  modifiedUnixMs: number;
}

export interface SessionDisconnectedNotification {
  reason: string;
  rolling: RollingStatusDto | null;
  savedPath: string | null;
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

export interface WatchInfo {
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

export interface WatchValue {
  id: number;
  value: string;
  rawHex: string | null;
  address: string | null;
  error: string | null;
}
