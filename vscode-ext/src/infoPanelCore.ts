import type { MemoryBuildBaseline, ProbeInventoryItem } from "./shared/infoProtocol";
import type { ElfMemoryMap, FreezePeripheralDto, MemoryMapSymbol } from "./shared/protocol";

export type PeripheralCategory = "watchdog" | "timer" | "comms";

export interface GroupedPeripherals {
  category: PeripheralCategory;
  items: FreezePeripheralDto[];
}

export function categorizePeripheral(name: string): PeripheralCategory {
  const lower = name.toLowerCase();
  if (lower.includes("wdg")) return "watchdog";
  if (lower.includes("tim")) return "timer";
  return "comms";
}

export function groupFreezePeripherals(items: FreezePeripheralDto[]): GroupedPeripherals[] {
  const buckets: Record<PeripheralCategory, FreezePeripheralDto[]> = {
    watchdog: [],
    timer: [],
    comms: [],
  };
  for (const item of items) {
    buckets[categorizePeripheral(item.name)].push(item);
  }
  const sortNumAware = (a: FreezePeripheralDto, b: FreezePeripheralDto) =>
    a.name.localeCompare(b.name, undefined, { numeric: true, sensitivity: "base" });
  buckets.watchdog.sort(sortNumAware);
  buckets.timer.sort(sortNumAware);
  buckets.comms.sort(sortNumAware);

  const order: PeripheralCategory[] = ["watchdog", "timer", "comms"];
  return order
    .filter((category) => buckets[category].length > 0)
    .map((category) => ({ category, items: buckets[category] }));
}

export function quickFreezePresets(items: FreezePeripheralDto[]): {
  watchdogs: string[];
  advancedTimers: string[];
} {
  const watchdogs = items
    .filter((p) => categorizePeripheral(p.name) === "watchdog")
    .map((p) => p.name);
  const advancedTimers = items
    .filter((p) => /^(tim1|tim8|tim20|hrtim\d*)$/i.test(p.name))
    .map((p) => p.name);
  return { watchdogs, advancedTimers };
}

export function formatBytes(bytes: number): string {
  const abs = Math.abs(bytes);
  if (abs >= 1024 * 1024) {
    return `${(bytes / (1024 * 1024)).toFixed(2)} MB`;
  }
  if (abs >= 1024) {
    const kb = bytes / 1024;
    return `${kb >= 100 ? kb.toFixed(0) : kb.toFixed(1)} KB`;
  }
  return `${bytes} B`;
}

export function formatDeltaBytes(delta: number | null | undefined): string {
  if (delta === null || delta === undefined || delta === 0) return "";
  const sign = delta > 0 ? "+" : "-";
  return `${sign}${formatBytes(Math.abs(delta))}`;
}

export function normalizeSourceFile(raw: string | null, workspaceRoot: string | null): string {
  if (!raw) return "<unknown>";
  const normalized = raw.replace(/\\/g, "/");
  if (workspaceRoot) {
    const root = workspaceRoot.replace(/\\/g, "/").replace(/\/$/, "");
    if (normalized.startsWith(`${root}/`)) {
      return normalized.slice(root.length + 1);
    }
  }
  return normalized;
}

export function buildBaselineFromMap(
  map: ElfMemoryMap,
  elfMtimeMs: number | null,
  workspaceRoot: string | null,
): MemoryBuildBaseline {
  const regions: Record<string, number> = {};
  for (const region of map.regions) {
    regions[region.name] = region.usedBytes;
  }
  const files: Record<string, number> = {};
  for (const sym of map.symbols) {
    const key = normalizeSourceFile(sym.file, workspaceRoot);
    files[key] = (files[key] ?? 0) + sym.size;
  }
  return {
    elfMtimeMs,
    flashBytes: map.flashBytes,
    ramBytes: map.ramBytes,
    regions,
    files,
  };
}

export function regionDelta(
  name: string,
  usedBytes: number,
  baseline: MemoryBuildBaseline | null,
): number | null {
  if (!baseline || !(name in baseline.regions)) return null;
  return usedBytes - baseline.regions[name];
}

export interface FileDeltaEntry {
  file: string;
  size: number;
  delta: number;
}

export function computeFileDeltas(
  symbols: MemoryMapSymbol[],
  baseline: MemoryBuildBaseline | null,
  workspaceRoot: string | null,
  memoryKindFilter: "all" | "flash" | "ram",
): FileDeltaEntry[] {
  const current = new Map<string, number>();
  for (const sym of symbols) {
    if (memoryKindFilter !== "all" && sym.memoryKind !== memoryKindFilter) continue;
    const key = normalizeSourceFile(sym.file, workspaceRoot);
    current.set(key, (current.get(key) ?? 0) + sym.size);
  }
  const entries: FileDeltaEntry[] = [];
  for (const [file, size] of current) {
    const prev = baseline?.files[file] ?? size;
    entries.push({ file, size, delta: size - prev });
  }
  entries.sort((a, b) => Math.abs(b.delta) - Math.abs(a.delta) || b.size - a.size);
  return entries;
}

export interface TreemapTreeNode {
  name: string;
  path: string;
  size?: number;
  symbol?: MemoryMapSymbol;
  children?: TreemapTreeNode[];
}

/** Build a directory -> file -> symbol hierarchy suitable for `d3-hierarchy`. */
export function buildTreemapTree(
  symbols: MemoryMapSymbol[],
  workspaceRoot: string | null,
): TreemapTreeNode {
  const root: TreemapTreeNode = { name: "All", path: "", children: [] };
  const dirMap = new Map<string, TreemapTreeNode>();
  dirMap.set("", root);

  const ensureNode = (parentPath: string, name: string): TreemapTreeNode => {
    const full = parentPath ? `${parentPath}/${name}` : name;
    const existing = dirMap.get(full);
    if (existing) return existing;
    const parent = dirMap.get(parentPath) ?? root;
    const node: TreemapTreeNode = { name, path: full, children: [] };
    parent.children = parent.children ?? [];
    parent.children.push(node);
    dirMap.set(full, node);
    return node;
  };

  for (const sym of symbols) {
    if (sym.size <= 0) continue;
    const rel = normalizeSourceFile(sym.file, workspaceRoot);
    const parts = rel.split("/").filter(Boolean);
    let currentPath = "";
    if (parts.length === 0) {
      ensureNode("", "<unknown>");
      currentPath = "<unknown>";
    } else {
      for (const part of parts) {
        ensureNode(currentPath, part);
        currentPath = currentPath ? `${currentPath}/${part}` : part;
      }
    }
    const fileNode = dirMap.get(currentPath) ?? root;
    fileNode.children = fileNode.children ?? [];
    fileNode.children.push({
      name: sym.name,
      path: `${currentPath}::${sym.name}@${sym.rawAddress}`,
      size: sym.size,
      symbol: sym,
    });
  }

  return root;
}

export function matchSelectedProbeId(
  probes: ProbeInventoryItem[],
  probeKind: string | null | undefined,
  probeSelector: string | null | undefined,
): string {
  const kind = (probeKind ?? "").trim().toLowerCase();
  const sel = (probeSelector ?? "").trim();
  if ((!kind || kind === "auto") && !sel) return "auto";
  const exact = probes.find(
    (p) => p.kind.toLowerCase() === kind && p.selector.trim().toLowerCase() === sel.toLowerCase(),
  );
  if (exact) return exact.id;
  if (!kind && sel) {
    const bySel =
      probes.find(
        (p) => p.kind === "jlink" && p.selector.trim().toLowerCase() === sel.toLowerCase(),
      ) ?? probes.find((p) => p.selector.trim().toLowerCase() === sel.toLowerCase());
    if (bySel) return bySel.id;
  }
  if (kind && !sel) {
    const byKind = probes.find((p) => p.kind.toLowerCase() === kind && !p.selector);
    if (byKind) return byKind.id;
  }
  return `custom:${kind}:${sel}`;
}
