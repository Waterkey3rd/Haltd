import type { ElfMemoryMap, PathsInfo, ProjectSummary, TargetDescription } from "../protocol";

export interface ProbeInventoryItem {
  id: string;
  kind: string;
  selector: string;
  label: string;
  transport: string;
  serial?: string | null;
  detail?: string;
}

export interface SessionPulse {
  connected: boolean;
  daemonOnline: boolean;
  state: string;
  probeKind: string | null;
  device: string | null;
  speedKhz: number | null;
  rateHz: number | null;
  capabilities: {
    hss: boolean;
    nativeRtt: boolean;
    flashBp: boolean;
    hwBreakpoints: number;
  } | null;
  paths: PathsInfo | null;
}

export interface MemoryBuildBaseline {
  elfMtimeMs: number | null;
  flashBytes: number;
  ramBytes: number;
  regions: Record<string, number>;
  files: Record<string, number>;
}

export type PackAxisStatusDto =
  | { status: "verified"; evidence: string }
  | { status: "supportedUnverified"; gap: string }
  | { status: "previewOnly"; note: string }
  | { status: "unsupported"; reason: string };

export interface PackBackendRowDto {
  backend: string;
  displayName: string;
  previewChannelEnabled: boolean;
  identify: PackAxisStatusDto;
  connect: PackAxisStatusDto;
  uid: PackAxisStatusDto;
  debug: PackAxisStatusDto;
  flash: PackAxisStatusDto;
  notes: string;
}

export interface PackSupportMatrixDto {
  schemaVersion: number;
  rows: PackBackendRowDto[];
  policyNote: string;
}

export interface PackValidationResultDto {
  ok: boolean;
  path: string;
  pack?: {
    id: string;
    version: string;
    family: string;
    chipCount: number;
    regionCount: number;
    artifactsVerified: number;
    packDigestBlake3: string;
  };
  error?: string;
}

export interface InfoSnapshot {
  locale: string;
  workspaceName: string | null;
  workspaceRoot: string | null;
  project: ProjectSummary | null;
  target: TargetDescription | null;
  memoryMap: ElfMemoryMap | null;
  previousBuild: MemoryBuildBaseline | null;
  probes: ProbeInventoryItem[];
  probesScannedLan: boolean;
  svdStatus: "configured" | "cached" | "missing";
  svdResolvedPath: string | null;
  session: SessionPulse;
  loadingProbes: boolean;
  loadingMap: boolean;
  error: string | null;
  previewPackMatrix?: PackSupportMatrixDto | null;
  previewPackValidation?: PackValidationResultDto | null;
}

export interface InfoToast {
  message: string;
  canUndo: boolean;
  tone?: "ok" | "error";
}

export type InfoHostMessage =
  | { type: "snapshot"; data: InfoSnapshot }
  | { type: "session"; data: SessionPulse }
  | { type: "toast"; data: InfoToast }
  | { type: "view"; view: "overview" | "memmap" };

export type InfoWebviewMessage =
  | { type: "ready" }
  | { type: "refreshAll" }
  | { type: "refreshProbes"; lan: boolean }
  | { type: "selectProbe"; kind: string; selector: string }
  | { type: "openProbeWizard" }
  | { type: "openDevicePicker" }
  | { type: "selectElf"; path: string }
  | { type: "browseElf" }
  | { type: "setSpeed"; speed: number | "auto" }
  | { type: "setFlash"; flash: "changed" | "always" | "never" }
  | {
      type: "setDebugFlag";
      key: "runToMain" | "maskInterruptsOnStep" | "vectorCatch";
      value: boolean;
    }
  | { type: "setFreezeOnHalt"; peripherals: string[] }
  | { type: "undoLastWrite" }
  | { type: "fetchSvd" }
  | { type: "openConfigureWizard" }
  | { type: "openYaml"; which: "project" | "local" }
  | { type: "openServeLog" }
  | { type: "copyDiagnostics" }
  | { type: "buildAndReload" }
  | { type: "jumpToSource"; file: string; line: number | null }
  | { type: "addToLiveWatch"; expr: string }
  | { type: "validatePack"; path: string };
