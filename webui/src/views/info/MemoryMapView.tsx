/**
 * Info secondary view: Memory Map, Region Occupancy Bar, and Freeze-on-halt Picker.
 */

import { useEffect, useMemo, useRef, useState } from "preact/hooks";
import { getLocale } from "../../i18n";
import {
  IconBtn,
  KIT_ICONS,
  KitIcon,
  Segmented,
  SimpleTable,
  Tabs,
  useClickOutside,
} from "../../kit/ui";
import type {
  ElfMemoryMap,
  FreezePeripheralDto,
  PathsInfo,
  ProjectSummary,
  TargetDescription,
} from "../../protocol";
import {
  buildTreemapTree,
  categorizePeripheral,
  computeFileDeltas,
  formatBytes,
  formatDeltaBytes,
  groupFreezePeripherals,
  layoutSquarifiedTreemap,
  type MemoryBuildBaseline,
  normalizeSourceFile,
  type ProbeInventoryItem,
  quickFreezePresets,
  regionDelta,
  type TreemapTreeNode,
} from "./core";

export const lInfo = (en: string, zh: string) => (getLocale() === "zh-CN" ? zh : en);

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

const regionColor = (name: string, kind: string) =>
  /tcm|ccm/i.test(name)
    ? "var(--hi-region-tcm)"
    : kind === "flash"
      ? "var(--hi-region-flash)"
      : kind === "ram"
        ? "var(--hi-region-ram)"
        : "var(--hi-region-alt)";

export function RegionOccupancyBar(props: {
  name: string;
  kind: string;
  usedBytes: number;
  size: number;
  delta: number | null;
  pctDigits: number;
  selected?: boolean;
  onClick: () => void;
}) {
  const pct = props.size > 0 ? Math.min(100, (props.usedBytes / props.size) * 100) : 0;
  const deltaText = formatDeltaBytes(props.delta);
  return (
    <button
      type="button"
      class={`hi-bar-card${props.selected ? " is-selected" : ""}`}
      onClick={props.onClick}
    >
      <div class="hi-bar-head mono">
        <span class="hi-bar-name">{props.name}</span>
        <span class="ui-row" style="gap:6px;flex-wrap:wrap;font-size:11px">
          <span>
            {formatBytes(props.usedBytes)}
            {props.size > 0 ? ` / ${formatBytes(props.size)}` : ""}
          </span>
          {props.size > 0 && <span class="muted">{pct.toFixed(props.pctDigits)}%</span>}
          {deltaText && (
            <span class={props.delta && props.delta > 0 ? "is-pos" : "is-neg"}>{deltaText}</span>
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

export function FreezePickerStrip({
  available,
  selected,
  hasOverlay,
  onChange,
}: {
  available: FreezePeripheralDto[];
  selected: string[];
  hasOverlay: boolean;
  onChange: (next: string[]) => void;
}) {
  const [open, setOpen] = useState(false);
  const [query, setQuery] = useState("");
  const [pos, setPos] = useState({ left: 8, top: 8, width: 280 });
  const popRef = useRef<HTMLDivElement>(null);
  const btnRef = useRef<HTMLButtonElement>(null);
  const refs = useMemo(() => [popRef, btnRef], []);
  useClickOutside(open, refs, () => setOpen(false));

  if (!hasOverlay) {
    return (
      <span class="muted">
        {lInfo("No built-in DBGMCU freeze map for this device", "该型号无内置 DBGMCU 冻结表")}
      </span>
    );
  }
  const selectedSet = new Set(selected);
  const sorted = [...selectedSet].sort((a, b) =>
    a.localeCompare(b, undefined, { numeric: true, sensitivity: "base" }),
  );
  const toggle = (name: string) => {
    const next = new Set(selectedSet);
    if (next.has(name)) next.delete(name);
    else next.add(name);
    onChange([...next]);
  };
  const q = query.trim().toLowerCase();
  const groups = groupFreezePeripherals(
    q
      ? available.filter(
          (p) =>
            p.name.toLowerCase().includes(q) ||
            p.addr.toString(16).includes(q) ||
            categorizePeripheral(p.name).includes(q),
        )
      : available,
  );
  const presets = quickFreezePresets(available);

  return (
    <div class="ui-row" style="flex-wrap:wrap;gap:5px">
      {sorted.length === 0 ? (
        <span class="muted">{lInfo("None selected", "未配置")}</span>
      ) : (
        sorted.map((name) => (
          <span key={name} class="hi-chip mono">
            {name}
            <button
              type="button"
              class="ui-icon-btn"
              style="width:15px;height:15px"
              aria-label={`Remove ${name}`}
              onClick={() => toggle(name)}
            >
              <KitIcon path={KIT_ICONS.close} size={11} />
            </button>
          </span>
        ))
      )}
      <button
        ref={btnRef}
        type="button"
        class="ui-btn"
        aria-expanded={open}
        onClick={() => {
          if (!open && btnRef.current) {
            const r = btnRef.current.getBoundingClientRect();
            const width = Math.min(310, Math.max(200, window.innerWidth - 16));
            setPos({
              left: Math.max(8, Math.min(r.left, window.innerWidth - width - 8)),
              top: window.innerHeight - r.bottom >= 180 ? r.bottom + 4 : Math.max(8, r.top - 260),
              width,
            });
            setQuery("");
          }
          setOpen((v) => !v);
        }}
      >
        <KitIcon path={KIT_ICONS.plus} size={12} />
        <span>{lInfo("Select peripherals", "选择外设")}</span>
      </button>

      {open && (
        <div
          ref={popRef}
          class="ui-pop ui-col"
          role="dialog"
          aria-label={lInfo("Freeze on halt", "停机冻结")}
          style={{ left: `${pos.left}px`, top: `${pos.top}px`, width: `${pos.width}px` }}
        >
          <div class="ui-row hi-pop-bar">
            <KitIcon path={KIT_ICONS.search} size={13} />
            <input
              type="text"
              class="hi-bare-input"
              value={query}
              placeholder={lInfo("Filter peripherals by name or address…", "按名称或地址筛选外设…")}
              onInput={(e) => setQuery((e.target as HTMLInputElement).value)}
            />
          </div>
          <div class="ui-row hi-pop-bar" style="flex-wrap:wrap;gap:4px 10px">
            {presets.watchdogs.length > 0 && (
              <button
                type="button"
                class="ui-link"
                onClick={() => onChange([...new Set([...selectedSet, ...presets.watchdogs])])}
              >
                {lInfo("All watchdogs", "全部看门狗")}
              </button>
            )}
            {presets.advancedTimers.length > 0 && (
              <button
                type="button"
                class="ui-link"
                onClick={() => onChange([...new Set([...selectedSet, ...presets.advancedTimers])])}
              >
                {lInfo("PWM timers (TIM1/8/20)", "高级 PWM 定时器")}
              </button>
            )}
            <button type="button" class="ui-link" onClick={() => onChange([])}>
              {lInfo("Clear all", "清空")}
            </button>
          </div>
          <div style="overflow-y:auto;max-height:205px;padding:4px 0">
            {groups.length === 0 ? (
              <div class="muted" style="font-size:11px;padding:6px 10px">
                {lInfo("No symbols match the current filter.", "无匹配项")}
              </div>
            ) : (
              groups.map((g) => (
                <div key={g.category}>
                  <div class="muted" style="padding:4px 10px 2px;font-size:10.5px">
                    {g.category === "watchdog"
                      ? lInfo("Watchdogs", "看门狗")
                      : g.category === "timer"
                        ? lInfo("Timers", "定时器")
                        : lInfo("Comms & Clock", "通信与时钟")}
                  </div>
                  {g.items.map((item) => {
                    const checked = selectedSet.has(item.name);
                    return (
                      <button
                        key={item.name}
                        type="button"
                        class={`hi-sym-opt${checked ? " is-checked" : ""}`}
                        onClick={() => toggle(item.name)}
                      >
                        <span class="hi-check-box">
                          {checked && <KitIcon path={KIT_ICONS.check} size={10} />}
                        </span>
                        <span class="mono">{item.name}</span>
                        <span class="muted mono" style="font-size:10.5px">
                          0x{item.addr.toString(16).toUpperCase().padStart(8, "0")} [{item.bit}]
                        </span>
                      </button>
                    );
                  })}
                </div>
              ))
            )}
          </div>
        </div>
      )}
    </div>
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
      <div class="ui-empty">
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
    <div class="ui-col" style="flex:1">
      <div class="hi-mm-regions">
        {map.regions
          .filter((r) => r.usedBytes > 0 || r.size > 0)
          .map((r) => (
            <RegionOccupancyBar
              key={r.name}
              name={r.name}
              kind={r.kind}
              usedBytes={r.usedBytes}
              size={r.size}
              delta={showDelta ? regionDelta(r.name, r.usedBytes, snap.previousBuild) : null}
              pctDigits={1}
              selected={regionFilter === r.name}
              onClick={() => onRegionFilter(regionFilter === r.name ? null : r.name)}
            />
          ))}
      </div>

      <div class="ui-row hi-mm-controls">
        <Segmented
          value={kindFilter}
          onChange={setKindFilter}
          options={[
            ["all", lInfo("All", "全部")],
            ["flash", "Flash"],
            ["ram", "RAM"],
          ]}
        />
        <label class="ui-check">
          <input
            type="checkbox"
            checked={showDelta}
            onChange={(e) => setShowDelta((e.target as HTMLInputElement).checked)}
          />
          <span>{lInfo("Build delta", "构建变化")}</span>
        </label>
        <div class="ui-search hi-mm-search">
          <KitIcon path={KIT_ICONS.search} size={13} />
          <input
            type="text"
            value={query}
            placeholder={lInfo("Filter symbols or files…", "搜索符号或源文件…")}
            onInput={(e) => setQuery((e.target as HTMLInputElement).value)}
          />
        </div>
      </div>

      <div class="hi-mm-body">
        <div class="ui-col hi-mm-treemap">
          <div class="ui-row" style="flex-wrap:wrap;gap:4px;margin-bottom:6px;font-size:11.5px">
            <button type="button" class="ui-link" onClick={() => setDrillPath([])}>
              {lInfo("All", "全部")}
            </button>
            {drillPath.map((seg, idx) => (
              <span key={`${seg}-${idx}`}>
                <span class="muted">/ </span>
                <button
                  type="button"
                  class="ui-link"
                  onClick={() => setDrillPath(drillPath.slice(0, idx + 1))}
                >
                  {seg}
                </button>
              </span>
            ))}
          </div>
          <div ref={stageRef} class="hi-treemap-stage">
            {treemap.tiles.length === 0 ? (
              <div class="ui-empty">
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
                        <span
                          class="trunc mono"
                          style="font-size:11px;font-weight:500;max-width:100%"
                        >
                          {tile.node.name}
                        </span>
                        {h >= 36 && w >= 60 && (
                          <span class="muted mono" style="font-size:10px">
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

        <div class="ui-col" style="overflow:hidden">
          <Tabs
            class="hi-subtabs"
            active={tableTab}
            onSelect={setTableTab}
            items={[
              ["symbols", lInfo("Top symbols", "最大符号")],
              ["delta", lInfo("Largest delta", "最大变化")],
              ["sections", lInfo("Sections", "段表")],
            ]}
          />
          <div style="flex:1;overflow:auto;padding:0 6px 8px">
            {tableTab === "symbols" ? (
              <SimpleTable
                class="hi-fixed-table"
                cols={[
                  { label: lInfo("Symbol", "符号") },
                  { label: lInfo("Region", "分区"), width: "72px" },
                  { label: lInfo("Capacity", "大小"), class: "num", width: "78px" },
                  { width: "32px" },
                ]}
                rows={symbols.slice(0, 120).map((sym) => {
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
                            <span class="trunc mono hi-sym-name">{sym.name}</span>
                            <span class="trunc muted" style="font-size:10.5px;max-width:100%">
                              {fileLabel}
                            </span>
                          </button>
                        ) : (
                          <div class="ui-col" title={sym.name}>
                            <span class="trunc mono hi-sym-name">{sym.name}</span>
                            <span class="trunc muted" style="font-size:10.5px">
                              {rel}
                            </span>
                          </div>
                        )}
                      </td>
                      <td class="mono muted trunc" title={sym.region}>
                        {sym.region}
                      </td>
                      <td class="num mono">{formatBytes(sym.size)}</td>
                      <td style="text-align:right;padding-right:4px">
                        {sym.kind === "object" && (
                          <IconBtn
                            icon={KIT_ICONS.eye}
                            size={13}
                            title={lInfo("Add to Live Watch", "添加到 Live Watch")}
                            onClick={() => onAddToLiveWatch(sym.name)}
                          />
                        )}
                      </td>
                    </tr>
                  );
                })}
              />
            ) : tableTab === "delta" ? (
              <SimpleTable
                class="hi-fixed-table"
                cols={[
                  { label: lInfo("File", "文件") },
                  { label: lInfo("Capacity", "大小"), class: "num", width: "78px" },
                  { label: lInfo("Delta", "变化"), class: "num", width: "78px" },
                ]}
                rows={fileDeltas.slice(0, 80).map((item) => (
                  <tr key={item.file}>
                    <td class="mono trunc" title={item.file}>
                      {item.file}
                    </td>
                    <td class="num mono">{formatBytes(item.size)}</td>
                    <td
                      class={`num mono ${item.delta > 0 ? "is-pos" : item.delta < 0 ? "is-neg" : "muted"}`}
                    >
                      {item.delta === 0 ? "0" : formatDeltaBytes(item.delta)}
                    </td>
                  </tr>
                ))}
              />
            ) : (
              <SimpleTable
                class="hi-fixed-table"
                cols={[
                  { label: lInfo("Section", "段名") },
                  { label: "VMA", class: "num", width: "92px" },
                  { label: "LMA", class: "num", width: "92px" },
                  { label: lInfo("Capacity", "大小"), class: "num", width: "78px" },
                ]}
                rows={sections.map((sec) => (
                  <tr key={`${sec.name}-${sec.address}`}>
                    <td class="mono trunc" title={sec.name}>
                      {sec.name}
                    </td>
                    <td class="num mono muted">{sec.address}</td>
                    <td class="num mono muted">
                      {sec.lma && sec.lma !== sec.address ? sec.lma : "—"}
                    </td>
                    <td class="num mono">{formatBytes(sec.size)}</td>
                  </tr>
                ))}
              />
            )}
          </div>
        </div>
      </div>
    </div>
  );
}
