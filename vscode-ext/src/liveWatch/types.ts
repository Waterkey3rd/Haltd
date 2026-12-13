import type * as vscode from "vscode";
import type { WatchInfo } from "../dataClient";
import type {
  ColumnWidths,
  WatchColumnKey,
  WatchFormat,
  WatchpointAccess,
} from "../shared/liveWatchProtocol";

export const DEBUG_TYPE = "haltd";
export const UPDATE_COALESCE_MS = 50;
export const LOCALS_GROUP_ID = -1_000_000;
export const LOCALS_MAX_REEXPAND_DEPTH = 4;
export const LOCALS_STOP_FALLBACK_MS = 120;

export const RATES = [
  { label: "Off", description: "Refresh only when target stops", rateHz: 0 },
  { label: "1 Hz", rateHz: 1 },
  { label: "2 Hz", rateHz: 2 },
  { label: "5 Hz (Default)", rateHz: 5 },
  { label: "10 Hz", rateHz: 10 },
  { label: "20 Hz", rateHz: 20 },
];

export interface SavedWatch {
  expr: string;
  rateHz: number;
  format?: WatchFormat;
}

export interface SavedState {
  watches?: SavedWatch[];
  liveWatch?: {
    visibleColumns?: WatchColumnKey[];
    columnWidths?: Partial<ColumnWidths>;
    formats?: Record<string, WatchFormat>;
  };
}

export interface InternalNode {
  info: WatchInfo;
  key: string;
  depth: number;
  expanded: boolean;
  format: WatchFormat;
  prevValue: string | null;
  prevRawHex: string | null;
  lastChangedAtMs: number | null;
  changedOnStop: boolean;
}

export interface WatchpointEntry {
  address: string;
  size: number;
  access: WatchpointAccess;
  expression?: string;
}

export interface Surface {
  readonly id: string;
  readonly webview: vscode.Webview;
  isVisible(): boolean;
}

export interface LocalNodeMeta {
  variablesReference: number;
  parentVariablesReference: number;
  memoryReference: string | null;
  evaluateName: string | null;
  frameId: number;
}

export interface CachedStackFrame {
  id: number;
  name: string;
  index: number;
}

export interface DapThread {
  id: number;
  name?: string;
}

export interface DapStackFrame {
  id: number;
  name: string;
}

export interface DapScope {
  name: string;
  presentationHint?: string;
  variablesReference: number;
  expensive?: boolean;
}

export interface DapVariable {
  name: string;
  value: string;
  type?: string;
  variablesReference?: number;
  evaluateName?: string;
  memoryReference?: string;
  haltdRawHex?: string;
  haltdSize?: number;
  haltdBitRange?: string;
  haltdScalarKind?: WatchInfo["scalarKind"];
}

export interface LiveWatchHostActions {
  onAddToTimeline(expr: string): Promise<void>;
  onError(error: unknown, context: string): void;
}

export function isLocalId(id: number): boolean {
  return id <= LOCALS_GROUP_ID;
}

export function formatFrameLabel(index: number, rawName: string): string {
  const trimmed = rawName.trim() || "unknown";
  if (trimmed.endsWith(")") || trimmed.includes("[")) {
    return `Locals — #${index} ${trimmed}`;
  }
  return `Locals — #${index} ${trimmed}()`;
}

export function isWatchFormat(value: unknown): value is WatchFormat {
  return (
    value === "default" ||
    value === "dec" ||
    value === "uint" ||
    value === "hex" ||
    value === "bin" ||
    value === "float" ||
    value === "char"
  );
}

export function isColumnKey(value: unknown): value is WatchColumnKey {
  return value === "type" || value === "address" || value === "rate";
}
