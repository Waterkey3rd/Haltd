/**
 * Pure models and formatters bridging unified byte streams (RTT `0..15` + external
 * `16+` such as UART/CAN) and pluggable read-only `operator` parsers into `/rtt`.
 */

export interface PluginInputDecl {
  kind: "rawRtt" | "byteStream" | "scalarTrack";
  channel?: number | null;
  name?: string;
}

export interface PluginConfigFieldInfo {
  key: string;
  label: string;
  type: string;
  default: string;
  options: string[];
  env?: string | null;
}

export interface LiveOperatorSummary {
  operatorId: string;
  pluginId: string;
  channel: number | null;
  running: boolean;
  batchesProcessed: number;
  subscriberSkipped: number;
  derivedSeriesIds: number[];
  lastError: string | null;
}

export interface PluginSummaryInfo {
  id: string;
  name: string;
  version: string;
  role: "source" | "operator" | "tool" | "pack" | "decoder";
  archs: string[];
  description: string;
  origin: "builtin" | "user" | "workspace" | "explicit";
  dir: string;
  trustDigest: string;
  trusted: boolean;
  enabled: boolean;
  inputs: PluginInputDecl[];
  configSchema?: PluginConfigFieldInfo[];
  activeConfig?: Record<string, string>;
  runState: { state: string; restarts?: number; lastError?: string };
  liveOperator: LiveOperatorSummary | null;
  uiTitle: string | null;
  uiUrl: string | null;
  uiExtensionUrl?: string | null;
  uiSlot: "dialog" | "drawer" | "panel" | null;
}

export interface ExternalByteChannelInfo {
  channel: number;
  name: string;
  role: "source" | "derived";
  sourceGroup: string | null;
  ownerId: string | null;
  totalBytes: number;
  chunksReceived: number;
  droppedChunks: number;
}

export interface DerivedTableRowWire {
  tNs: number;
  cells: Record<string, unknown>;
}

export interface DerivedTableWire {
  id: string;
  name: string;
  columns: string[];
  rows: DerivedTableRowWire[];
}

export interface LiveOverlayIncremental {
  revision: number;
  operatorId: string;
  nextSeq: number;
  droppedRows: number;
  tables: DerivedTableWire[];
  warnings: string[];
}

/** True when a plugin is an operator capable of decoding RTT/UART/CAN byte streams. */
export function isByteStreamOperator(plugin: PluginSummaryInfo): boolean {
  if (plugin.role !== "operator") return false;
  if (!plugin.inputs || plugin.inputs.length === 0) return true;
  return plugin.inputs.some((i) => i.kind === "byteStream" || i.kind === "rawRtt");
}

/** Find the active live operator attached to a given byte-stream channel, if any. */
export function findLiveOperatorForChannel(
  liveOperators: readonly LiveOperatorSummary[],
  channel: number,
): LiveOperatorSummary | null {
  return liveOperators.find((op) => op.running && op.channel === channel) ?? null;
}

function normalizeLevelTag(raw: unknown): string {
  const s = String(raw ?? "")
    .trim()
    .toUpperCase();
  if (!s) return "";
  if (s === "E" || s === "ERR" || s === "ERROR" || s === "FATAL" || s === "CRIT") return "[E]";
  if (s === "W" || s === "WARN" || s === "WARNING") return "[W]";
  if (s === "I" || s === "INFO") return "[I]";
  if (s === "D" || s === "DBG" || s === "DEBUG" || s === "TRACE") return "[D]";
  return `[${s}]`;
}

/**
 * Format one `DerivedTableRow` emitted by any parser plugin (`printf`, `defmt`,
 * or custom binary protocol) as a clean log console line preserving level tags.
 */
export function formatDerivedRowAsLogLine(
  row: DerivedTableRowWire,
  columns: readonly string[],
): string {
  const cells = row.cells ?? {};
  const parts: string[] = [];

  const levelTag = normalizeLevelTag(cells.level ?? cells.severity);
  if (levelTag) parts.push(levelTag);

  const target = cells.target ?? cells.tag ?? cells.module;
  if (target !== undefined && target !== null && String(target).trim() !== "") {
    parts.push(`[${String(target).trim()}]`);
  }

  const msg = cells.message ?? cells.msg ?? cells.text;
  if (msg !== undefined && msg !== null) {
    parts.push(String(msg));
  }

  const loc = cells.location ?? cells.file;
  if (loc !== undefined && loc !== null && String(loc).trim() !== "") {
    parts.push(`(${String(loc).trim()})`);
  }

  // Append extra structured columns (or all columns when no `message` field exists).
  const consumed = new Set([
    "level",
    "severity",
    "target",
    "tag",
    "module",
    "message",
    "msg",
    "text",
    "location",
    "file",
  ]);
  const orderedCols = columns.length > 0 ? columns : Object.keys(cells);
  const extras: string[] = [];
  for (const col of orderedCols) {
    if (consumed.has(col)) continue;
    const val = cells[col];
    if (val === undefined || val === null || val === "") continue;
    extras.push(`${col}=${typeof val === "object" ? JSON.stringify(val) : String(val)}`);
  }
  if (extras.length > 0) {
    parts.push(extras.join(" "));
  }

  return parts.length > 0 ? parts.join(" ") : JSON.stringify(cells);
}

/** Format raw binary bytes as compact hex + printable ASCII lines for unparsed binary channels. */
export function formatHexPreview(
  bytes: Uint8Array,
  byteOffset: number | bigint = 0,
  width = 16,
): string {
  if (bytes.length === 0) return "";
  const lines: string[] = [];
  for (let i = 0; i < bytes.length; i += width) {
    const slice = bytes.subarray(i, Math.min(bytes.length, i + width));
    const addr = (BigInt(byteOffset) + BigInt(i)).toString(16).padStart(6, "0");
    const hex = Array.from(slice, (b) => b.toString(16).padStart(2, "0")).join(" ");
    const pad = "   ".repeat(Math.max(0, width - slice.length));
    const ascii = Array.from(slice, (b) =>
      b >= 32 && b <= 126 ? String.fromCharCode(b) : ".",
    ).join("");
    lines.push(`${addr}: ${hex}${pad}  |${ascii}|`);
  }
  return `${lines.join("\n")}\n`;
}
