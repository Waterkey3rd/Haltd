import { useEffect, useMemo, useRef, useState } from "preact/hooks";
import { KitIcon } from "../../kit/ui";
import type { InfoSnapshot } from "../../shared/infoProtocol";
import {
  buildTreemapTree,
  computeFileDeltas,
  formatBytes,
  formatDeltaBytes,
  layoutSquarifiedTreemap,
  normalizeSourceFile,
  regionDelta,
  type TreemapTreeNode,
} from "./core";
import { type InfoLocale, tInfo } from "./i18n";
import { INFO_ICONS, regionColor } from "./OverviewView";

type TableTab = "symbols" | "delta" | "sections";
type MemKindFilter = "all" | "flash" | "ram";

function findSubtree(root: TreemapTreeNode, path: string[]): TreemapTreeNode {
  let node = root;
  for (const seg of path) {
    const child = node.children?.find((c) => c.name === seg);
    if (!child) break;
    node = child;
  }
  return node;
}

export function MemoryMapView(props: {
  snap: InfoSnapshot;
  locale: InfoLocale;
  regionFilter: string | null;
  onRegionFilter: (name: string | null) => void;
  onJumpToSource: (file: string, line: number | null) => void;
  onAddToLiveWatch: (expr: string) => void;
}) {
  const { snap, locale, regionFilter, onRegionFilter } = props;
  const map = snap.memoryMap;
  const [kindFilter, setKindFilter] = useState<MemKindFilter>("all");
  const [tableTab, setTableTab] = useState<TableTab>("symbols");
  const [showDelta, setShowDelta] = useState(true);
  const [query, setQuery] = useState("");
  const [drillPath, setDrillPath] = useState<string[]>([]);
  const [stageSize, setStageSize] = useState<{ w: number; h: number }>({ w: 320, h: 220 });
  const stageRef = useRef<HTMLDivElement>(null);

  useEffect(() => {
    setDrillPath([]);
  }, [regionFilter, kindFilter]);

  useEffect(() => {
    const el = stageRef.current;
    if (!el) return;
    const sync = () => {
      const w = Math.max(180, el.clientWidth || 320);
      const h = Math.max(170, el.clientHeight || 220);
      setStageSize((prev) => (prev.w === w && prev.h === h ? prev : { w, h }));
    };
    sync();
    const ro = new ResizeObserver(sync);
    ro.observe(el);
    return () => ro.disconnect();
  }, [map]);

  const symbols = useMemo(() => {
    if (!map) return [];
    const q = query.trim().toLowerCase();
    return map.symbols.filter((sym) => {
      if (regionFilter && sym.region !== regionFilter) return false;
      if (kindFilter !== "all" && sym.memoryKind !== kindFilter) return false;
      if (q) {
        const rel = normalizeSourceFile(sym.file, snap.workspaceRoot).toLowerCase();
        if (!sym.name.toLowerCase().includes(q) && !rel.includes(q)) return false;
      }
      return true;
    });
  }, [map, regionFilter, kindFilter, query, snap.workspaceRoot]);

  const treemapLayout = useMemo(() => {
    if (symbols.length === 0) return { total: 0, tiles: [] };
    const tree = buildTreemapTree(symbols, snap.workspaceRoot);
    const sub = findSubtree(tree, drillPath);
    return layoutSquarifiedTreemap(sub, stageSize.w, stageSize.h, 2);
  }, [symbols, snap.workspaceRoot, drillPath, stageSize]);

  if (!map) {
    return (
      <div class="hi-empty-state">
        {snap.loadingMap ? tInfo(locale, "memoryLoading") : tInfo(locale, "memoryUnavailable")}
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
          .map((region) => {
            const pct = region.size > 0 ? Math.min(100, (region.usedBytes / region.size) * 100) : 0;
            const delta = showDelta
              ? regionDelta(region.name, region.usedBytes, snap.previousBuild)
              : null;
            const deltaText = formatDeltaBytes(delta);
            return (
              <button
                key={region.name}
                type="button"
                class={`hi-mm-region-bar${regionFilter === region.name ? " is-selected" : ""}`}
                onClick={() => onRegionFilter(regionFilter === region.name ? null : region.name)}
              >
                <div class="hi-bar-head">
                  <span class="hi-bar-name hi-mono">{region.name}</span>
                  <span class="hi-bar-vals hi-mono">
                    <span>
                      {formatBytes(region.usedBytes)}
                      {region.size > 0 ? ` / ${formatBytes(region.size)}` : ""}
                    </span>
                    {region.size > 0 ? <span class="hi-muted">{pct.toFixed(1)}%</span> : null}
                    {deltaText ? (
                      <span class={`hi-delta ${delta && delta > 0 ? "is-pos" : "is-neg"}`}>
                        {deltaText}
                      </span>
                    ) : null}
                  </span>
                </div>
                <div class="hi-bar-track">
                  <div
                    class="hi-bar-fill"
                    style={{
                      width: `${pct.toFixed(2)}%`,
                      background: regionColor(region.name, region.kind),
                    }}
                  />
                </div>
              </button>
            );
          })}
      </div>

      <div class="hi-mm-controls">
        <div class="hi-segmented">
          {(
            [
              ["all", "filterAll"],
              ["flash", "filterFlash"],
              ["ram", "filterRam"],
            ] as const
          ).map(([mode, key]) => (
            <button
              key={mode}
              type="button"
              class={`hi-seg-btn${kindFilter === mode ? " is-active" : ""}`}
              onClick={() => setKindFilter(mode)}
            >
              {tInfo(locale, key)}
            </button>
          ))}
        </div>

        <label class="hi-check-label">
          <input
            type="checkbox"
            checked={showDelta}
            onChange={(e) => setShowDelta((e.target as HTMLInputElement).checked)}
          />
          <span>{tInfo(locale, "showDelta")}</span>
        </label>

        <div class="hi-mm-search">
          <KitIcon path={INFO_ICONS.search} size={13} />
          <input
            type="text"
            value={query}
            placeholder={tInfo(locale, "symbolFilterPlaceholder")}
            onInput={(e) => setQuery((e.target as HTMLInputElement).value)}
          />
        </div>
      </div>

      <div class="hi-mm-body">
        <div class="hi-mm-treemap-pane">
          <div class="hi-breadcrumbs">
            <button type="button" class="hi-crumb" onClick={() => setDrillPath([])}>
              {tInfo(locale, "treemapAll")}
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
            {treemapLayout.tiles.length === 0 ? (
              <div class="hi-empty-inline">{tInfo(locale, "treemapEmpty")}</div>
            ) : (
              treemapLayout.tiles.map((tile) => {
                const w = Math.max(0, tile.x1 - tile.x0);
                const h = Math.max(0, tile.y1 - tile.y0);
                if (w < 3 || h < 3) return null;
                const pct = ((tile.value / Math.max(1, treemapLayout.total)) * 100).toFixed(1);
                const isLeaf = Boolean(tile.node.symbol);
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
                      if (isLeaf && tile.node.symbol?.file) {
                        props.onJumpToSource(tile.node.symbol.file, tile.node.symbol.line);
                      } else if (!isLeaf && tile.node.children && tile.node.children.length > 0) {
                        setDrillPath([...drillPath, tile.node.name]);
                      }
                    }}
                  >
                    {w >= 46 && h >= 22 ? (
                      <>
                        <span class="hi-tile-name hi-mono">{tile.node.name}</span>
                        {h >= 36 && w >= 60 ? (
                          <span class="hi-tile-size hi-mono">
                            {formatBytes(tile.value)} ({pct}%)
                          </span>
                        ) : null}
                      </>
                    ) : null}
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
                ["symbols", "viewTopSymbols"],
                ["delta", "viewLargestDelta"],
                ["sections", "viewSections"],
              ] as const
            ).map(([tab, key]) => (
              <button
                key={tab}
                type="button"
                class={`hi-subtab${tableTab === tab ? " is-active" : ""}`}
                onClick={() => setTableTab(tab)}
              >
                {tInfo(locale, key)}
              </button>
            ))}
          </div>

          <div class="hi-mm-table-wrap">
            {tableTab === "symbols" ? (
              <table class="hi-table">
                <thead>
                  <tr>
                    <th>{tInfo(locale, "colSymbol")}</th>
                    <th class="hi-col-region">{tInfo(locale, "colRegion")}</th>
                    <th class="hi-num hi-col-size">{tInfo(locale, "colSize")}</th>
                    <th class="hi-col-action" />
                  </tr>
                </thead>
                <tbody>
                  {symbols.slice(0, 120).map((sym) => {
                    const rel = normalizeSourceFile(sym.file, snap.workspaceRoot);
                    return (
                      <tr key={`${sym.rawAddress}-${sym.name}`}>
                        <td>
                          {sym.file ? (
                            <button
                              type="button"
                              class="hi-sym-btn"
                              title={`${sym.name}\n${rel}${sym.line ? `:${sym.line}` : ""}`}
                              onClick={() => props.onJumpToSource(sym.file!, sym.line)}
                            >
                              <span class="hi-sym-name hi-mono">{sym.name}</span>
                              <span class="hi-sym-file hi-muted">
                                {rel}
                                {sym.line ? `:${sym.line}` : ""}
                              </span>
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
                          {sym.kind === "object" ? (
                            <button
                              type="button"
                              class="hi-icon-btn"
                              title={tInfo(locale, "addWatch")}
                              aria-label={tInfo(locale, "addWatch")}
                              onClick={() => props.onAddToLiveWatch(sym.name)}
                            >
                              <KitIcon path={INFO_ICONS.eye} size={13} />
                            </button>
                          ) : null}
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
                    <th>{tInfo(locale, "colFile")}</th>
                    <th class="hi-num hi-col-size">{tInfo(locale, "colSize")}</th>
                    <th class="hi-num hi-col-size">{tInfo(locale, "colDelta")}</th>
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
                    <th>{tInfo(locale, "colSection")}</th>
                    <th class="hi-num hi-col-addr">{tInfo(locale, "colVma")}</th>
                    <th class="hi-num hi-col-addr">{tInfo(locale, "colLma")}</th>
                    <th class="hi-num hi-col-size">{tInfo(locale, "colSize")}</th>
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
