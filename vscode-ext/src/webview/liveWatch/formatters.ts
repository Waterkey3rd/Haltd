import type { WatchColumnKey, WatchFormat, WatchRowNode } from "../../shared/liveWatchProtocol";

export const ROW_HEIGHT_PX = 24;
export const VIEWPORT_OVERSCAN_PX = 96;

export const COLUMN_LABELS: Record<WatchColumnKey, string> = {
  type: "Type",
  address: "Address",
  rate: "Rate",
};

export const FORMAT_OPTIONS: Array<{ key: WatchFormat; short: string; label: string }> = [
  { key: "default", short: "auto", label: "Default" },
  { key: "dec", short: "dec", label: "Signed Decimal" },
  { key: "uint", short: "uint", label: "Unsigned Decimal" },
  { key: "hex", short: "hex", label: "Hexadecimal" },
  { key: "bin", short: "bin", label: "Binary (0b)" },
  { key: "float", short: "flt", label: "IEEE-754 Float" },
  { key: "char", short: "chr", label: "ASCII Char" },
];

export const FORMAT_SHORT_BY_KEY = new Map<WatchFormat, string>(
  FORMAT_OPTIONS.map((opt) => [opt.key, opt.short]),
);

export const RATE_OPTIONS = [
  { value: 0, label: "Stop" },
  { value: 1, label: "1 Hz" },
  { value: 2, label: "2 Hz" },
  { value: 5, label: "5 Hz" },
  { value: 10, label: "10 Hz" },
  { value: 20, label: "20 Hz" },
];

// Reusable scratch buffer to avoid per-cell allocations during IEEE-754 formatting.
const SCALAR_BUF = new ArrayBuffer(8);
const SCALAR_VIEW = new DataView(SCALAR_BUF);

export function isLocalsGroup(row: WatchRowNode): boolean {
  return row.rowKind === "localsGroup";
}

export function isLocalRow(row: WatchRowNode): boolean {
  return row.rowKind === "local";
}

export function isEditableExprRow(row: WatchRowNode): boolean {
  return !isLocalsGroup(row) && !isLocalRow(row) && row.parent === null;
}

export function isRemovableRow(row: WatchRowNode): boolean {
  return !isLocalsGroup(row) && !isLocalRow(row);
}

export function isWritableValueRow(row: WatchRowNode): boolean {
  return !isLocalsGroup(row) && row.writable && !row.stale;
}

export function parseBitWidth(row: WatchRowNode): number {
  if (row.bitRange) {
    const m = row.bitRange.match(/^\[(\d+)(?::(\d+))?\]$/);
    if (m) {
      const hi = Number(m[1]);
      const lo = m[2] !== undefined ? Number(m[2]) : hi;
      return Math.max(1, hi - lo + 1);
    }
  }
  return Math.max(8, Math.min(64, (row.size ?? 4) * 8));
}

export function groupBinary(bitsStr: string): string {
  const pad = Math.ceil(bitsStr.length / 4) * 4;
  const padded = bitsStr.padStart(pad, "0");
  const parts: string[] = [];
  for (let i = 0; i < padded.length; i += 4) {
    parts.push(padded.slice(i, i + 4));
  }
  return `0b${parts.join("_")}`;
}

export function formatScalarValue(row: WatchRowNode): string {
  if (row.error) {
    return row.error;
  }
  if (row.format === "default" || !row.rawHex) {
    return row.value;
  }
  let raw: bigint;
  try {
    raw = BigInt(row.rawHex);
  } catch {
    return row.value;
  }
  const bits = parseBitWidth(row);
  const mask = bits >= 64 ? 0xffff_ffff_ffff_ffffn : (1n << BigInt(bits)) - 1n;
  const uval = raw & mask;
  const signBit = 1n << BigInt(bits - 1);

  switch (row.format) {
    case "uint":
      return uval.toString(10);
    case "dec": {
      const sval = uval >= signBit ? uval - (1n << BigInt(bits)) : uval;
      return sval.toString(10);
    }
    case "hex": {
      const digits = Math.max(1, Math.ceil(bits / 4));
      return `0x${uval.toString(16).padStart(digits, "0")}`;
    }
    case "bin":
      return groupBinary(uval.toString(2).padStart(bits, "0"));
    case "float": {
      if (bits <= 32) {
        SCALAR_VIEW.setUint32(0, Number(uval & 0xffff_ffffn), true);
        const f = SCALAR_VIEW.getFloat32(0, true);
        return Number.isFinite(f) ? String(Number(f.toPrecision(7))) : String(f);
      }
      SCALAR_VIEW.setBigUint64(0, uval, true);
      const d = SCALAR_VIEW.getFloat64(0, true);
      return String(d);
    }
    case "char": {
      const byteCount = Math.max(1, Math.min(8, Math.ceil(bits / 8)));
      const chars: string[] = [];
      for (let i = 0; i < byteCount; i++) {
        const b = Number((uval >> BigInt(i * 8)) & 0xffn);
        if (b === 0) break;
        if (b === 10) chars.push("\\n");
        else if (b === 13) chars.push("\\r");
        else if (b === 9) chars.push("\\t");
        else if (b >= 0x20 && b <= 0x7e) chars.push(String.fromCharCode(b));
        else chars.push(`\\x${b.toString(16).padStart(2, "0")}`);
      }
      return byteCount === 1 ? `'${chars.join("") || "\\0"}'` : `"${chars.join("")}"`;
    }
    default:
      return row.value;
  }
}

export function formatTooltip(row: WatchRowNode): string {
  const lines = [row.expr];
  if (row.type) lines.push(`Type: ${row.type}`);
  if (row.address) lines.push(`Address: ${row.address}${row.bitRange ?? ""}`);
  if (row.rawHex) lines.push(`Raw Hex: ${row.rawHex}`);
  if (row.prevValue !== null && (row.lastChangedAtMs !== null || row.changedOnStop)) {
    const ago =
      row.lastChangedAtMs !== null
        ? ` (${((Date.now() - row.lastChangedAtMs) / 1000).toFixed(1)}s ago)`
        : "";
    lines.push(
      `Prev: ${row.prevValue}${row.prevRawHex ? ` (${row.prevRawHex})` : ""} -> Now: ${row.value}${ago}`,
    );
  }
  if (row.error) lines.push(`Error: ${row.error}`);
  return lines.join("\n");
}

export function filterWatchRows(
  rows: WatchRowNode[],
  byId: Map<number, WatchRowNode>,
  filterText: string,
): WatchRowNode[] {
  const needle = filterText.trim().toLowerCase();
  if (!needle) {
    return rows;
  }
  const rootCache = new Map<number, number>();
  const rootOf = (row: WatchRowNode): number => {
    const cached = rootCache.get(row.id);
    if (cached !== undefined) {
      return cached;
    }
    let cur: WatchRowNode | undefined = row;
    while (cur && cur.parent !== null) {
      const parentCached = rootCache.get(cur.parent);
      if (parentCached !== undefined) {
        rootCache.set(row.id, parentCached);
        return parentCached;
      }
      cur = byId.get(cur.parent);
    }
    const rootId = cur?.id ?? row.id;
    rootCache.set(row.id, rootId);
    return rootId;
  };
  const matchingRoots = new Set<number>();
  for (const row of rows) {
    const hay = `${row.name} ${row.expr} ${row.type} ${row.value}`.toLowerCase();
    if (hay.includes(needle)) {
      matchingRoots.add(rootOf(row));
    }
  }
  return rows.filter((r) => matchingRoots.has(rootOf(r)));
}
