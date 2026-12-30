import type { ElfMemoryMap, FreezePeripheralDto, MemoryMapSymbol } from "../../protocol";

export interface ProbeInventoryItem {
  id: string;
  kind: string;
  selector: string;
  label: string;
  transport: string;
  serial?: string | null;
}

export interface MemoryBuildBaseline {
  elfMtimeMs: number | null;
  flashBytes: number;
  ramBytes: number;
  regions: Record<string, number>;
  files: Record<string, number>;
}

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
  return {
    watchdogs: items.filter((p) => categorizePeripheral(p.name) === "watchdog").map((p) => p.name),
    advancedTimers: items
      .filter((p) => /^(tim1|tim8|tim20|hrtim\d*)$/i.test(p.name))
      .map((p) => p.name),
  };
}

export function formatBytes(bytes: number): string {
  const abs = Math.abs(bytes);
  if (abs >= 1024 * 1024) return `${(bytes / (1024 * 1024)).toFixed(2)} MB`;
  if (abs >= 1024) {
    const kb = bytes / 1024;
    return `${kb >= 100 ? kb.toFixed(0) : kb.toFixed(1)} KB`;
  }
  return `${bytes} B`;
}

export function formatDeltaBytes(delta: number | null | undefined): string {
  if (delta === null || delta === undefined || delta === 0) return "";
  return `${delta > 0 ? "+" : "-"}${formatBytes(Math.abs(delta))}`;
}

export function normalizeSourceFile(raw: string | null, workspaceRoot: string | null): string {
  if (!raw) return "<unknown>";
  const normalized = raw.replace(/\\/g, "/");
  if (workspaceRoot) {
    const root = workspaceRoot.replace(/\\/g, "/").replace(/\/$/, "");
    if (normalized.startsWith(`${root}/`)) return normalized.slice(root.length + 1);
  }
  return normalized;
}

export function buildBaselineFromMap(
  map: ElfMemoryMap,
  elfMtimeMs: number | null,
  workspaceRoot: string | null,
): MemoryBuildBaseline {
  const regions: Record<string, number> = {};
  for (const region of map.regions) regions[region.name] = region.usedBytes;
  const files: Record<string, number> = {};
  for (const sym of map.symbols) {
    const key = normalizeSourceFile(sym.file, workspaceRoot);
    files[key] = (files[key] ?? 0) + sym.size;
  }
  return { elfMtimeMs, flashBytes: map.flashBytes, ramBytes: map.ramBytes, regions, files };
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

export function buildTreemapTree(
  symbols: MemoryMapSymbol[],
  workspaceRoot: string | null,
): TreemapTreeNode {
  const root: TreemapTreeNode = { name: "All", path: "", children: [] };
  const dirMap = new Map<string, TreemapTreeNode>([["", root]]);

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

export function subtreeValue(node: TreemapTreeNode): number {
  if (!node.children || node.children.length === 0) return node.size ?? 0;
  let sum = 0;
  for (const c of node.children) sum += subtreeValue(c);
  return sum;
}

export interface TreemapRect {
  readonly node: TreemapTreeNode;
  readonly value: number;
  readonly x0: number;
  readonly y0: number;
  readonly x1: number;
  readonly y1: number;
}

/**
 * Zero-dependency Bruls-Huizing-van Wijk squarified treemap layout (replaces `d3-hierarchy`).
 */
export function layoutSquarifiedTreemap(
  subtree: TreemapTreeNode,
  width: number,
  height: number,
  padding = 2,
): { total: number; tiles: TreemapRect[] } {
  const items = (subtree.children ?? [])
    .map((node) => ({ node, value: subtreeValue(node) }))
    .filter((i) => i.value > 0)
    .sort((a, b) => b.value - a.value);

  const total = items.reduce((s, i) => s + i.value, 0);
  if (total <= 0 || width <= 0 || height <= 0) {
    return { total: 0, tiles: [] };
  }

  const areaScale = (width * height) / total;
  const scaled = items.map((item) => ({ ...item, area: item.value * areaScale }));
  const tiles: TreemapRect[] = [];

  let x = 0;
  let y = 0;
  let w = width;
  let h = height;

  const worstRatio = (row: typeof scaled, side: number): number => {
    const sum = row.reduce((s, r) => s + r.area, 0);
    if (sum <= 0 || side <= 0) return Infinity;
    let maxA = 0;
    let minA = Infinity;
    for (const r of row) {
      if (r.area > maxA) maxA = r.area;
      if (r.area < minA) minA = r.area;
    }
    const s2 = side * side;
    return Math.max((s2 * maxA) / (sum * sum), (sum * sum) / (s2 * minA));
  };

  let idx = 0;
  while (idx < scaled.length && w > 0 && h > 0) {
    const horizontal = w >= h;
    const shortSide = horizontal ? h : w;
    const row = [scaled[idx++]];
    let curWorst = worstRatio(row, shortSide);
    while (idx < scaled.length) {
      const next = [...row, scaled[idx]];
      const nextWorst = worstRatio(next, shortSide);
      if (nextWorst > curWorst) break;
      row.push(scaled[idx++]);
      curWorst = nextWorst;
    }

    const rowArea = row.reduce((s, r) => s + r.area, 0);
    const thick = shortSide > 0 ? rowArea / shortSide : 0;
    let offset = 0;
    for (const item of row) {
      const len = thick > 0 ? item.area / thick : 0;
      const rx0 = horizontal ? x : x + offset;
      const ry0 = horizontal ? y + offset : y;
      const rx1 = horizontal ? x + thick : rx0 + len;
      const ry1 = horizontal ? ry0 + len : y + thick;
      const half = padding * 0.5;
      tiles.push({
        node: item.node,
        value: item.value,
        x0: Math.round(rx0 + half),
        y0: Math.round(ry0 + half),
        x1: Math.round(rx1 - half),
        y1: Math.round(ry1 - half),
      });
      offset += len;
    }

    if (horizontal) {
      x += thick;
      w = Math.max(0, w - thick);
    } else {
      y += thick;
      h = Math.max(0, h - thick);
    }
  }

  return { total, tiles };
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
