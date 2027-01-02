import type { Client } from "../../client";
import type { OperatorBinding, WatchInfo } from "../../protocol";
import type {
  WatchpointAccess,
  WatchRowNode,
  WatchScalarKind,
} from "../../shared/liveWatchProtocol";

export type LocalItem = {
  name: string;
  value: string;
  type?: string;
  evaluateName?: string;
  memoryReference?: string;
  variablesReference: number;
  haltdRawHex?: string;
  haltdBitRange?: string;
  haltdSize?: number;
  haltdScalarKind?: WatchScalarKind;
};
export type LocalScope = { variablesReference: number; variables: LocalItem[] };
export type LocalBinding = OperatorBinding & { stopId: number };
export type Watchpoint = { address: string; size: number; access: WatchpointAccess };

export function localWatchInfo(id: number, parent: number, local: LocalItem): WatchInfo {
  return {
    id,
    parent,
    name: local.name,
    expr: local.evaluateName ?? local.name,
    type: local.type ?? "",
    value: local.value,
    address: local.memoryReference ?? null,
    size: local.haltdSize ?? null,
    rawHex: local.haltdRawHex ?? null,
    bitRange: local.haltdBitRange ?? null,
    scalarKind: local.haltdScalarKind ?? null,
    expandable: local.variablesReference > 0,
    writable: Boolean(local.memoryReference && local.haltdScalarKind),
    rateHz: 0,
    error: null,
    plottable: false,
    stale: false,
  };
}

export async function localPin(client: Client, row: WatchRowNode, params: object) {
  if (!row.address) throw new Error("This local has no target memory address");
  const resolved = await client
    .call<{ matched: boolean; resolved: string; address: string | null }>("symbols.resolve", {
      candidates: [row.expr],
      ...params,
    })
    .catch(() => null);
  if (resolved?.matched && Number(resolved.address) === Number(row.address)) {
    return { expr: resolved.resolved, stackAddress: false };
  }
  if (!row.type) throw new Error("This local has no known target type");
  return { expr: `*(${row.type}*)${row.address}`, stackAddress: true };
}

export function makeWatchRow(
  info: WatchInfo,
  depth: number,
  format: WatchRowNode["format"],
  watchpoint: WatchpointAccess | null,
): WatchRowNode {
  return {
    ...info,
    key: info.expr,
    depth,
    expanded: false,
    format: format,
    prevValue: null,
    prevRawHex: null,
    lastChangedAtMs: null,
    elapsedMs: null,
    changedOnStop: false,
    watchpoint: watchpoint,
  };
}

export interface OfflineNode {
  name: string;
  expr: string;
  type: string;
  address: string | null;
  size: number | null;
  bitRange: string | null;
  scalarKind: WatchScalarKind | null;
  expandable: boolean;
  plottable: boolean;
  children: OfflineNode[];
}

export function offlineWatchInfo(
  id: number,
  expr: string,
  rateHz: number,
  parent: number | null,
  inspected?: OfflineNode | null,
  error: string | null = null,
): WatchInfo {
  return {
    id,
    parent,
    name: inspected?.name || expr,
    expr: inspected?.expr || expr,
    type: inspected?.type || "",
    expandable: Boolean(inspected?.expandable),
    writable: false,
    rateHz,
    value: "—",
    error,
    plottable: Boolean(inspected?.plottable),
    address: inspected?.address ?? null,
    bitRange: inspected?.bitRange ?? null,
    size: inspected?.size ?? null,
    rawHex: null,
    scalarKind: inspected?.scalarKind ?? null,
  };
}
