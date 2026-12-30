import type { WatchFeedback } from "../watchClient";

export type WatchColumnKey = "type" | "address" | "rate";
export type WatchFormat = "default" | "dec" | "uint" | "hex" | "bin" | "float" | "char";
export type WatchScalarKind = "bool" | "float" | "signed" | "unsigned" | "enum" | "pointer";
export type WatchpointAccess = "write" | "readWrite" | "read";
export type TargetRunState = "disconnected" | "running" | "halted";
export type WatchRowKind = "watch" | "localsGroup" | "local";
export type ColumnWidths = Record<"name" | "value" | WatchColumnKey, number>;

export const ALL_OPTIONAL_COLUMNS: readonly WatchColumnKey[] = ["type", "address", "rate"];
export const DEFAULT_COLUMN_WIDTHS: ColumnWidths = {
  name: 220,
  value: 190,
  type: 130,
  address: 112,
  rate: 66,
};

export interface SymbolCompletionItem {
  name: string;
  type: string;
  address: string;
}

export interface WatchRowNode extends WatchFeedback {
  id: number;
  parent: number | null;
  key: string;
  depth: number;
  name: string;
  expr: string;
  type: string;
  expandable: boolean;
  expanded: boolean;
  writable: boolean;
  rateHz: number;
  value: string;
  rawHex: string | null;
  scalarKind: WatchScalarKind | null;
  size: number | null;
  bitRange: string | null;
  address: string | null;
  error: string | null;
  plottable: boolean;
  format: WatchFormat;
  prevValue: string | null;
  prevRawHex: string | null;
  lastChangedAtMs: number | null;
  elapsedMs: number | null;
  changedOnStop: boolean;
  watchpoint: WatchpointAccess | null;
  rowKind?: WatchRowKind;
  stale?: boolean;
}
