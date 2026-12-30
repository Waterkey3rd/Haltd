import { useEffect, useMemo, useRef, useState } from "preact/hooks";
import { KitIcon } from "../../kit/ui";
import type { ElfMemoryMap, PathsInfo, ProjectSummary, TargetDescription } from "../../protocol";
import {
  buildTreemapTree,
  computeFileDeltas,
  formatBytes,
  formatDeltaBytes,
  layoutSquarifiedTreemap,
  type MemoryBuildBaseline,
  normalizeSourceFile,
  type ProbeInventoryItem,
  regionDelta,
  type TreemapTreeNode,
} from "./core";
import { INFO_ICONS, lInfo } from "./InfoSections";

export type PackAxisStatusDto =
  | { status: "verified"; evidence: string }
  | { status: "supportedUnverified"; gap: string }
  | { status: "previewOnly"; note: string }
  | { status: "unsupported"; reason: string };

export interface PackMatrixDto {
  schemaVersion: number;
  policyNote: string;
  rows: Array<{
    backend: string;
    displayName: string;
    v2Enabled: boolean;
    identify: PackAxisStatusDto;
    connect: PackAxisStatusDto;
    uid: PackAxisStatusDto;
    debug: PackAxisStatusDto;
    flash: PackAxisStatusDto;
    notes: string;
  }>;
}

export interface PackValidationDto {
  ok: boolean;
  path: string;
  pack?: {
    id: string;
    version: string;
    family: string;
    chipCount: number;
    regionCount: number;
    packDigestBlake3: string;
  };
  error?: string;
}

export interface InfoSnap {
  workspaceRoot: string | null;
  project: ProjectSummary | null;
  target: TargetDescription | null;
  memoryMap: ElfMemoryMap | null;
  previousBuild: MemoryBuildBaseline | null;
  probes: ProbeInventoryItem[];
  probesScannedLan: boolean;
  svdStatus: "configured" | "cached" | "missing";
  svdResolvedPath: string | null;
  session: {
    connected: boolean;
    daemonOnline: boolean;
    probeKind: string | null;
    device: string | null;
    speedKhz: number | null;
    capabilities: {
      hss: boolean;
      nativeRtt: boolean;
      flashBp: boolean;
      hwBreakpoints: number;
    } | null;
    paths: PathsInfo | null;
  };
  packMatrix: PackMatrixDto | null;
  packValidation: PackValidationDto | null;
}

export function regionColor(name: string, kind: string): string {
  const lower = name.toLowerCase();
  if (lower.includes("tcm") || lower.includes("ccm")) return "var(--hi-region-tcm)";
  return kind === "flash"
    ? "var(--hi-region-flash)"
    : kind === "ram"
      ? "var(--hi-region-ram)"
      : "var(--hi-region-alt)";
}

export function RegionOccupancyBar(props: {
  name: string;
  kind: string;
  usedBytes: number;
  size: number;
  delta: number | null;
  pctDigits: number;
  className: string;
  onClick: () => void;
}) {
  const pct = props.size > 0 ? Math.min(100, (props.usedBytes / props.size) * 100) : 0;
  const deltaText = formatDeltaBytes(props.delta);
  return (
    <button type="button" class={props.className} onClick={props.onClick}>
      <div class="hi-bar-head">
        <span class="hi-bar-name hi-mono">{props.name}</span>
        <span class="hi-bar-vals hi-mono">
          <span>
            {formatBytes(props.usedBytes)}
            {props.size > 0 ? ` / ${formatBytes(props.size)}` : ""}
          </span>
          {props.size > 0 && <span class="hi-muted">{pct.toFixed(props.pctDigits)}%</span>}
          {deltaText && (
            <span class={`hi-delta ${props.delta && props.delta > 0 ? "is-pos" : "is-neg"}`}>
              {deltaText}
            </span>
          )}
        </span>
      </div>
      <div class="hi-bar-track">
        <div
          class="hi-bar-fill"
          style={{ width: `${pct.toFixed(2)}%`, background: regionColor(props.name, props.kind) }}
        />
      </div>
    </button>
  );
}

function findSubtree(root: TreemapTreeNode, path: string[]): TreemapTreeNode {
  let node = root;
  for (const seg of path) {
    const child = node.children?.find((c) => c.name === seg);
    if (!child) break;
    node = child;
  }
  return node;
}

export function MemoryMapView({
  snap,
  regionFilter,
  onRegionFilter,
  onJumpToSource,
  onAddToLiveWatch,
}: {
  snap: InfoSnap;
  regionFilter: string | null;
  onRegionFilter: (name: string | null) => void;
  onJumpToSource: (file: string, line: number | null) => void;
  onAddToLiveWatch: (expr: string) => void;
}) {
  const map = snap.memoryMap;
  const [kindFilter, setKindFilter] = useState<"all" | "flash" | "ram">("all");
  const [tableTab, setTableTab] = useState<"symbols" | "delta" | "sections">("symbols");
  const [showDelta, setShowDelta] = useState(true);
  const [query, setQuery] = useState("");
  const [drillPath, setDrillPath] = useState<string[]>([]);
  const [stageSize, setStageSize] = useState({ w: 320, h: 220 });
  const stageRef = useRef<HTMLDivElement>(null);

  useEffect(() => setDrillPath([]), [regionFilter, kindFilter]);
  useEffect(() => {
    const el = stageRef.current;
    if (!el) return;
    const sync = () => {
      const w = Math.max(180, el.clientWidth || 320);
      const h = Math.max(170, el.clientHeight || 220);
      setStageSize((p) => (p.w === w && p.h === h ? p : { w, h }));
    };
    sync();
    const ro = new ResizeObserver(sync);
    ro.observe(el);
    return () => ro.disconnect();
  }, [map]);

  const symbols = useMemo(() => {
    if (!map) return [];
    const q = query.trim().toLowerCase();
    return map.symbols.filter(
      (sym) =>
        (!regionFilter || sym.region === regionFilter) &&
        (kindFilter === "all" || sym.memoryKind === kindFilter) &&
        (!q ||
          sym.name.toLowerCase().includes(q) ||
          normalizeSourceFile(sym.file, snap.workspaceRoot).toLowerCase().includes(q)),
    );
  }, [map, regionFilter, kindFilter, query, snap.workspaceRoot]);

  const treemap = useMemo(
    () =>
      symbols.length === 0
        ? { total: 0, tiles: [] }
        : layoutSquarifiedTreemap(
            findSubtree(buildTreemapTree(symbols, snap.workspaceRoot), drillPath),
            stageSize.w,
            stageSize.h,
            2,
          ),
    [symbols, snap.workspaceRoot, drillPath, stageSize],
  );

  if (!map) {
    return (
      <div class="hi-empty-state">
        {lInfo(
          "Build firmware to inspect Flash and RAM usage.",
          "编译固件后即可查看 Flash 与 RAM 占用。",
        )}
      </div>
    );
  }

  const fileDeltas =
    tableTab === "delta"
      ? computeFileDeltas(map.symbols, snap.previousBuild, snap.workspaceRoot, kindFilter)
      : [];
  const sections =
    tableTab === "sections"
      ? map.sections.filter(
          (s) =>
            (!regionFilter || s.region === regionFilter) &&
            (kindFilter === "all" || s.kind === kindFilter),
        )
      : [];

  return (
    <div class="hi-view-pane hi-view-memmap">
      <div class="hi-mm-regions">
        {map.regions
          .filter((r) => r.usedBytes > 0 || r.size > 0)
          .map((region) => (
            <RegionOccupancyBar
              key={region.name}
              name={region.name}
              kind={region.kind}
              usedBytes={region.usedBytes}
              size={region.size}
              delta={
                showDelta ? regionDelta(region.name, region.usedBytes, snap.previousBuild) : null
              }
              pctDigits={1}
              className={`hi-mm-region-bar${regionFilter === region.name ? " is-selected" : ""}`}
              onClick={() => onRegionFilter(regionFilter === region.name ? null : region.name)}
            />
          ))}
      </div>

      <div class="hi-mm-controls">
        <div class="hi-segmented">
          {(
            [
              ["all", "All", "全部"],
              ["flash", "Flash", "Flash"],
              ["ram", "RAM", "RAM"],
            ] as const
          ).map(([mode, en, zh]) => (
            <button
              key={mode}
              type="button"
              class={`hi-seg-btn${kindFilter === mode ? " is-active" : ""}`}
              onClick={() => setKindFilter(mode)}
            >
              {lInfo(en, zh)}
            </button>
          ))}
        </div>
        <label class="hi-check-label">
          <input
            type="checkbox"
            checked={showDelta}
            onChange={(e) => setShowDelta((e.target as HTMLInputElement).checked)}
          />
          <span>{lInfo("Build delta", "构建变化")}</span>
        </label>
        <div class="hi-mm-search">
          <KitIcon path={INFO_ICONS.search} size={13} />
          <input
            type="text"
            value={query}
            placeholder={lInfo("Filter symbols or files…", "搜索符号或源文件…")}
            onInput={(e) => setQuery((e.target as HTMLInputElement).value)}
          />
        </div>
      </div>

      <div class="hi-mm-body">
        <div class="hi-mm-treemap-pane">
          <div class="hi-breadcrumbs">
            <button type="button" class="hi-crumb" onClick={() => setDrillPath([])}>
              {lInfo("All", "全部")}
            </button>
            {drillPath.map((seg, idx) => (
              <span key={`${seg}-${idx}`}>
                <span class="hi-crumb-sep">/</span>
                <button
                  type="button"
                  class="hi-crumb"
                  onClick={() => setDrillPath(drillPath.slice(0, idx + 1))}
                >
                  {seg}
                </button>
              </span>
            ))}
          </div>
          <div ref={stageRef} class="hi-treemap-stage">
            {treemap.tiles.length === 0 ? (
              <div class="hi-empty-inline">
                {lInfo("No symbols match the current filter.", "无匹配符号")}
              </div>
            ) : (
              treemap.tiles.map((tile) => {
                const w = Math.max(0, tile.x1 - tile.x0);
                const h = Math.max(0, tile.y1 - tile.y0);
                if (w < 3 || h < 3) return null;
                const pct = ((tile.value / Math.max(1, treemap.total)) * 100).toFixed(1);
                const memKind =
                  tile.node.symbol?.memoryKind ?? (kindFilter === "ram" ? "ram" : "flash");
                return (
                  <button
                    key={tile.node.path}
                    type="button"
                    class="hi-tile"
                    title={`${tile.node.name}\n${formatBytes(tile.value)} (${pct}%)`}
                    style={{
                      left: `${(tile.x0 / stageSize.w) * 100}%`,
                      top: `${(tile.y0 / stageSize.h) * 100}%`,
                      width: `${(w / stageSize.w) * 100}%`,
                      height: `${(h / stageSize.h) * 100}%`,
                      "--tile-accent": regionColor(tile.node.symbol?.region ?? "", memKind),
                    }}
                    onClick={() => {
                      if (tile.node.symbol?.file)
                        onJumpToSource(tile.node.symbol.file, tile.node.symbol.line);
                      else if (!tile.node.symbol && tile.node.children?.length)
                        setDrillPath([...drillPath, tile.node.name]);
                    }}
                  >
                    {w >= 46 && h >= 22 && (
                      <>
                        <span class="hi-tile-name hi-mono">{tile.node.name}</span>
                        {h >= 36 && w >= 60 && (
                          <span class="hi-tile-size hi-mono">
                            {formatBytes(tile.value)} ({pct}%)
                          </span>
                        )}
                      </>
                    )}
                  </button>
                );
              })
            )}
          </div>
        </div>

        <div class="hi-mm-table-pane">
          <div class="hi-subtabs">
            {(
              [
                ["symbols", "Top symbols", "最大符号"],
                ["delta", "Largest delta", "最大变化"],
                ["sections", "Sections", "段表"],
              ] as const
            ).map(([tab, en, zh]) => (
              <button
                key={tab}
                type="button"
                class={`hi-subtab${tableTab === tab ? " is-active" : ""}`}
                onClick={() => setTableTab(tab)}
              >
                {lInfo(en, zh)}
              </button>
            ))}
          </div>
          <div class="hi-mm-table-wrap">
            {tableTab === "symbols" ? (
              <table class="hi-table">
                <thead>
                  <tr>
                    <th>{lInfo("Symbol", "符号")}</th>
                    <th class="hi-col-region">{lInfo("Region", "分区")}</th>
                    <th class="hi-num hi-col-size">{lInfo("Capacity", "大小")}</th>
                    <th class="hi-col-action" />
                  </tr>
                </thead>
                <tbody>
                  {symbols.slice(0, 120).map((sym) => {
                    const rel = normalizeSourceFile(sym.file, snap.workspaceRoot);
                    const fileLabel = `${rel}${sym.line ? `:${sym.line}` : ""}`;
                    return (
                      <tr key={`${sym.rawAddress}-${sym.name}`}>
                        <td>
                          {sym.file ? (
                            <button
                              type="button"
                              class="hi-sym-btn"
                              title={`${sym.name}\n${fileLabel}`}
                              onClick={() => sym.file && onJumpToSource(sym.file, sym.line)}
                            >
                              <span class="hi-sym-name hi-mono">{sym.name}</span>
                              <span class="hi-sym-file hi-muted">{fileLabel}</span>
                            </button>
                          ) : (
                            <div class="hi-sym-cell" title={sym.name}>
                              <span class="hi-sym-name hi-mono">{sym.name}</span>
                              <span class="hi-sym-file hi-muted">{rel}</span>
                            </div>
                          )}
                        </td>
                        <td class="hi-mono hi-muted hi-truncate" title={sym.region}>
                          {sym.region}
                        </td>
                        <td class="hi-num hi-mono">{formatBytes(sym.size)}</td>
                        <td class="hi-row-actions">
                          {sym.kind === "object" && (
                            <button
                              type="button"
                              class="hi-icon-btn"
                              title={lInfo("Add to Live Watch", "添加到 Live Watch")}
                              aria-label={lInfo("Add to Live Watch", "添加到 Live Watch")}
                              onClick={() => onAddToLiveWatch(sym.name)}
                            >
                              <KitIcon path={INFO_ICONS.eye} size={13} />
                            </button>
                          )}
                        </td>
                      </tr>
                    );
                  })}
                </tbody>
              </table>
            ) : tableTab === "delta" ? (
              <table class="hi-table">
                <thead>
                  <tr>
                    <th>{lInfo("File", "文件")}</th>
                    <th class="hi-num hi-col-size">{lInfo("Capacity", "大小")}</th>
                    <th class="hi-num hi-col-size">{lInfo("Delta", "变化")}</th>
                  </tr>
                </thead>
                <tbody>
                  {fileDeltas.slice(0, 80).map((item) => (
                    <tr key={item.file}>
                      <td class="hi-mono hi-truncate" title={item.file}>
                        {item.file}
                      </td>
                      <td class="hi-num hi-mono">{formatBytes(item.size)}</td>
                      <td
                        class={`hi-num hi-mono ${item.delta > 0 ? "is-pos" : item.delta < 0 ? "is-neg" : "hi-muted"}`}
                      >
                        {item.delta === 0 ? "0" : formatDeltaBytes(item.delta)}
                      </td>
                    </tr>
                  ))}
                </tbody>
              </table>
            ) : (
              <table class="hi-table">
                <thead>
                  <tr>
                    <th>{lInfo("Section", "段名")}</th>
                    <th class="hi-num hi-col-addr">VMA</th>
                    <th class="hi-num hi-col-addr">LMA</th>
                    <th class="hi-num hi-col-size">{lInfo("Capacity", "大小")}</th>
                  </tr>
                </thead>
                <tbody>
                  {sections.map((sec) => (
                    <tr key={`${sec.name}-${sec.address}`}>
                      <td class="hi-mono hi-truncate" title={sec.name}>
                        {sec.name}
                      </td>
                      <td class="hi-num hi-mono hi-muted">{sec.address}</td>
                      <td class="hi-num hi-mono hi-muted">
                        {sec.lma && sec.lma !== sec.address ? sec.lma : "—"}
                      </td>
                      <td class="hi-num hi-mono">{formatBytes(sec.size)}</td>
                    </tr>
                  ))}
                </tbody>
              </table>
            )}
          </div>
        </div>
      </div>
    </div>
  );
}
