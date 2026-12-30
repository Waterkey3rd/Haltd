/**
 * Unified Info & Memory Map view talking directly to the daemon `Client` WebSocket.
 */

import { useCallback, useEffect, useMemo, useRef, useState } from "preact/hooks";
import type { Client } from "../../client";
import {
  isEmbeddedInIdeHost,
  openSourceInHost,
  pickPathInHost,
  runHostAction,
  subscribeHostCommands,
} from "../../core/hostBridge";
import { IconBtn, KIT_ICONS, KitIcon, Segmented, Tabs, useClickOutside } from "../../kit/ui";
import type { ElfMemoryMap, PathsInfo, ProjectSummary, TargetDescription } from "../../protocol";
import {
  buildBaselineFromMap,
  type MemoryBuildBaseline,
  matchSelectedProbeId,
  type ProbeInventoryItem,
  regionDelta,
} from "./core";
import { InfoDisclosures, PackMatrixSection, SessionDetails } from "./InfoDisclosures";
import {
  FreezePickerStrip,
  type InfoSnap,
  lInfo,
  MemoryMapView,
  type PackMatrixDto,
  type PackValidationDto,
  RegionOccupancyBar,
} from "./MemoryMapView";

const SPEED_OPTIONS: ReadonlyArray<[string, number | "auto"]> = [
  ["1 MHz", 1000],
  ["2 MHz", 2000],
  ["4 MHz", 4000],
  ["8 MHz", 8000],
  ["12 MHz", 12000],
  ["24 MHz", 24000],
  ["Auto", "auto"],
];

function resolvePreviousBuild(
  root: string | null,
  map: ElfMemoryMap | null,
  elfMtimeMs: number | null,
): MemoryBuildBaseline | null {
  if (!root) return null;
  const key = `haltd.info.baseline.v1:${root}`;
  try {
    const raw = localStorage.getItem(key);
    const stored = raw
      ? (JSON.parse(raw) as {
          previous: MemoryBuildBaseline | null;
          current: MemoryBuildBaseline | null;
        })
      : null;
    if (!map) return stored?.previous ?? null;
    const next = buildBaselineFromMap(map, elfMtimeMs, root);
    if (!stored?.current) {
      localStorage.setItem(key, JSON.stringify({ previous: null, current: next }));
      return null;
    }
    if (
      stored.current.elfMtimeMs !== elfMtimeMs ||
      stored.current.flashBytes !== next.flashBytes ||
      stored.current.ramBytes !== next.ramBytes
    ) {
      localStorage.setItem(key, JSON.stringify({ previous: stored.current, current: next }));
      return stored.current;
    }
    return stored.previous;
  } catch {
    return null;
  }
}

function formatAge(mtimeMs: number | null | undefined): string {
  if (!mtimeMs) return "";
  const s = Math.max(0, Math.floor((Date.now() - mtimeMs) / 1000));
  return s < 60
    ? `${s}s`
    : s < 3600
      ? `${Math.floor(s / 60)}m`
      : s < 86400
        ? `${Math.floor(s / 3600)}h`
        : `${Math.floor(s / 86400)}d`;
}

export function InfoApp({
  client,
  getWorkspace,
  onAddToLiveWatch,
}: {
  client: Client;
  getWorkspace: () => string | null;
  onAddToLiveWatch?: (expr: string) => void;
}) {
  const embedded = isEmbeddedInIdeHost();
  const [snap, setSnap] = useState<InfoSnap | null>(null);
  const [activeView, setActiveView] = useState<"overview" | "memmap">("overview");
  const [regionFilter, setRegionFilter] = useState<string | null>(null);
  const [toast, setToast] = useState<{ message: string; tone: "ok" | "error" } | null>(null);
  const [pulseOpen, setPulseOpen] = useState(false);
  const [pulsePos, setPulsePos] = useState({ left: 8, top: 36 });

  const wsOverrideRef = useRef<string | null>(null);
  const probesRef = useRef<{ items: ProbeInventoryItem[]; lan: boolean }>({
    items: [],
    lan: false,
  });
  const packValRef = useRef<PackValidationDto | null>(null);
  const pulseBtnRef = useRef<HTMLButtonElement>(null);
  const pulsePopRef = useRef<HTMLDivElement>(null);
  const pulseRefs = useMemo(() => [pulsePopRef, pulseBtnRef], []);
  const toastTimerRef = useRef<number | undefined>(undefined);
  useClickOutside(pulseOpen, pulseRefs, () => setPulseOpen(false));

  const showToast = useCallback((message: string, tone: "ok" | "error" = "ok") => {
    setToast({ message, tone });
    if (toastTimerRef.current !== undefined) window.clearTimeout(toastTimerRef.current);
    toastTimerRef.current = window.setTimeout(() => setToast(null), 3500);
  }, []);

  const refreshProbes = useCallback(
    async (lan: boolean) => {
      try {
        const rep = await client.call<{
          probes?: Array<{
            kind: string;
            selector: string;
            transport?: string;
            product?: string;
            serial?: string | null;
            ambiguous?: boolean;
          }>;
        }>("probe.list", { includeLan: lan });
        probesRef.current = {
          lan,
          items: (rep.probes ?? [])
            .filter((r) => !r.ambiguous)
            .map((r, idx) => {
              const selector = r.selector?.trim() || r.serial?.trim() || "";
              const transport = r.transport || "usb";
              const name = r.product?.trim() || r.kind.toUpperCase();
              const label = selector ? `${name} (${selector})` : name;
              return {
                id: `${r.kind}:${selector || idx}`,
                kind: r.kind,
                selector,
                label: transport === "tcp" ? `${label} [LAN]` : label,
                transport,
                serial: r.serial ?? null,
              };
            }),
        };
      } catch {}
    },
    [client],
  );

  const fetchAll = useCallback(
    async (scanProbes = false) => {
      if (!client.isConnected) return;
      try {
        if (scanProbes) await refreshProbes(false);
        const [status, paths, packMatrix] = await Promise.all([
          client
            .call<{
              connected?: boolean;
              probeKind?: string | null;
              device?: string | null;
              speedKhz?: number | null;
              workspace?: string | null;
              capabilities?: InfoSnap["session"]["capabilities"];
            }>("session.status")
            .catch(() => null),
          client.call<PathsInfo>("paths.info").catch(() => null),
          client.call<PackMatrixDto>("pack.matrix").catch(() => null),
        ]);
        const ws =
          wsOverrideRef.current ||
          getWorkspace()?.trim() ||
          new URLSearchParams(window.location.search).get("workspace")?.trim() ||
          status?.workspace ||
          null;
        const project = ws
          ? await client.call<ProjectSummary>("project.discover", { dir: ws }).catch(() => null)
          : null;
        const dev = project?.device ?? status?.device ?? null;
        const [target, memoryMap, svd] = await Promise.all([
          dev
            ? client.call<TargetDescription>("target.describe", { device: dev }).catch(() => null)
            : null,
          ws || project?.elf
            ? client
                .call<ElfMemoryMap>("symbols.memoryMap", {
                  ...(ws ? { workspace: ws } : {}),
                  ...(project?.elf ? { elf: project.elf } : {}),
                  ...(dev ? { device: dev } : {}),
                })
                .catch(() => null)
            : null,
          dev
            ? client
                .call<{ status: "configured" | "cached" | "missing"; path: string | null }>(
                  "svd.resolve",
                  { device: dev, ...(project?.svd ? { configured: project.svd } : {}) },
                )
                .catch(() => null)
            : null,
        ]);
        setSnap({
          workspaceRoot: ws,
          project,
          target,
          memoryMap,
          previousBuild: resolvePreviousBuild(ws, memoryMap, project?.elfMtimeMs ?? null),
          probes: probesRef.current.items,
          probesScannedLan: probesRef.current.lan,
          svdStatus: svd?.status ?? (project?.svd ? "configured" : "missing"),
          svdResolvedPath: svd?.path ?? project?.svd ?? null,
          session: {
            connected: Boolean(status?.connected),
            daemonOnline: Boolean(status),
            probeKind: status?.probeKind ?? null,
            device: status?.device ?? null,
            speedKhz: status?.speedKhz ?? null,
            capabilities: status?.capabilities ?? null,
            paths,
          },
          packMatrix,
          packValidation: packValRef.current,
        });
      } catch (err) {
        showToast(err instanceof Error ? err.message : String(err), "error");
      }
    },
    [client, getWorkspace, refreshProbes, showToast],
  );

  useEffect(() => {
    const offConn = client.subscribeConnection((ok) => ok && void fetchAll(true));
    const offHost = subscribeHostCommands((msg) => {
      if (msg.type === "haltd:refresh") void fetchAll(false);
      else if (msg.type === "haltd:info-view") setActiveView(msg.view);
      else if (msg.type === "haltd:set-workspace" && msg.workspace) {
        wsOverrideRef.current = msg.workspace;
        void fetchAll(false);
      }
    });
    if (client.isConnected) void fetchAll(true);
    return () => {
      offConn();
      offHost();
    };
  }, [client, fetchAll]);

  const ws = snap?.workspaceRoot ?? null;
  const runRpc = async (fn: () => Promise<void>) => {
    if (!ws) return showToast("No workspace active", "error");
    try {
      await fn();
      await fetchAll(false);
    } catch (err) {
      showToast(err instanceof Error ? err.message : String(err), "error");
    }
  };
  const patchProject = (project: Record<string, unknown>) =>
    runRpc(async () => {
      const res = await client.call<{ wroteFile?: string | null }>("project.patch", {
        dir: ws,
        project,
      });
      if (res.wroteFile) {
        showToast(`Synced to .haltd/${res.wroteFile === "local" ? "local" : "project"}.yaml`);
      }
    });
  const selectProbe = (kind: string, selector: string) =>
    runRpc(async () => {
      const r = await client.call<{ applied?: boolean }>("probe.select", {
        dir: ws,
        kind,
        selector: kind === "auto" ? "" : selector,
      });
      if (r.applied) showToast("Synced to .haltd/local.yaml");
    });
  const validatePack = (path: string) => {
    void client
      .call<PackValidationDto>("pack.validate", { manifestPath: path })
      .then((res) => {
        packValRef.current = res;
        return fetchAll(false);
      })
      .catch((e) => {
        packValRef.current = { ok: false, path, error: e instanceof Error ? e.message : String(e) };
        void fetchAll(false);
      });
  };
  const addWatch = (expr: string) => {
    if (onAddToLiveWatch && !embedded) onAddToLiveWatch(expr);
    else if (!runHostAction("addToLiveWatch", { expr })) {
      const url = new URL("/watch", location.origin);
      url.searchParams.set("expr", expr);
      window.open(url.toString(), "_blank", "noopener");
    }
  };

  const s = snap?.session;
  const p = snap?.project;
  const pulseLabel = s?.connected
    ? [s.probeKind || "Probe", s.device, s.speedKhz ? `${s.speedKhz / 1000} MHz` : null]
        .filter(Boolean)
        .join(" ")
    : s?.daemonOnline
      ? lInfo("Daemon ready", "守护进程就绪")
      : lInfo("Offline", "离线");
  const currentProbeId = matchSelectedProbeId(snap?.probes ?? [], p?.probeKind, p?.probeSelector);
  const customProbe = currentProbeId.startsWith("custom:")
    ? [p?.probeKind, p?.probeSelector].filter(Boolean).join(" ") || currentProbeId
    : "";
  const elfs = p?.discoveredElfs ?? [];
  const currentElf = p?.elf ?? "";
  const curSpeed: number | "auto" = p?.speedAuto ? "auto" : (p?.speedKhz ?? 4000);
  const flashMode = p?.flash === "always" || p?.flash === "never" ? p.flash : "changed";
  const primaryRegions = (snap?.memoryMap?.regions ?? [])
    .filter((r) => r.usedBytes > 0 || r.size > 0)
    .slice(0, 5);

  return (
    <>
      <header class="ui-row hi-header">
        <Tabs
          class="hi-nav"
          active={activeView}
          onSelect={setActiveView}
          items={[
            ["overview", lInfo("Overview", "概览")],
            ["memmap", lInfo("Memory Map", "内存 Map")],
          ]}
        />
        <button
          ref={pulseBtnRef}
          type="button"
          class={`hi-pulse-btn${s?.connected ? " is-live" : s?.daemonOnline ? " is-idle" : ""}`}
          onClick={() => {
            if (!pulseOpen && pulseBtnRef.current) {
              const r = pulseBtnRef.current.getBoundingClientRect();
              setPulsePos({
                left: Math.max(8, Math.min(r.left, window.innerWidth - 304)),
                top: r.bottom + 4,
              });
            }
            setPulseOpen((v) => !v);
          }}
        >
          <span class="hi-dot">●</span>
          <span class="mono trunc">{pulseLabel}</span>
        </button>
        {toast && (
          <div class={`hi-toast${toast.tone === "error" ? " is-error" : ""}`}>
            <span class="trunc">{toast.message}</span>
          </div>
        )}
        <div class="ui-row hi-header-actions">
          <IconBtn
            icon={KIT_ICONS.refresh}
            title={lInfo("Refresh all", "刷新全部")}
            onClick={() => void fetchAll(true)}
          />
          {embedded && (
            <>
              <IconBtn
                icon={KIT_ICONS.sliders}
                title={lInfo("Configure project wizard", "一键配置向导")}
                onClick={() => runHostAction("openConfigureWizard")}
              />
              <IconBtn
                icon={KIT_ICONS.fileCode}
                title={lInfo("Open .haltd/project.yaml", "打开 .haltd/project.yaml")}
                onClick={() => runHostAction("openYaml", { which: "project" })}
              />
            </>
          )}
        </div>
      </header>

      <main class="ui-col" style="flex:1;overflow:auto">
        {!snap?.workspaceRoot ? (
          <div>
            <div class="ui-empty">
              {lInfo(
                "Open a firmware folder to inspect project configuration and ELF memory layout.",
                "打开固件工作区目录即可查看工程配置与 ELF 内存布局。",
              )}
            </div>
            {snap?.packMatrix && (
              <PackMatrixSection
                matrix={snap.packMatrix}
                validation={snap.packValidation}
                onValidate={validatePack}
                defaultOpen
              />
            )}
          </div>
        ) : activeView === "memmap" ? (
          <MemoryMapView
            snap={snap}
            regionFilter={regionFilter}
            onRegionFilter={setRegionFilter}
            onJumpToSource={(file, line) => openSourceInHost(file, line ?? undefined)}
            onAddToLiveWatch={addWatch}
          />
        ) : (
          <div>
            <div class="hi-overview-grid">
              <section class="hi-pane hi-pane-controls">
                <div class="hi-pane-title">{lInfo("Target & Debug", "目标与调试")}</div>
                <div class="ui-col" style="gap:7px">
                  <div class="hi-kv-row">
                    <div class="hi-kv-label trunc">{lInfo("Probe", "探针")}</div>
                    <div class="ui-row" style="gap:4px">
                      <select
                        class="ui-select"
                        style="flex:1 1 0"
                        aria-label={lInfo("Probe", "探针")}
                        value={currentProbeId}
                        onChange={(e) => {
                          const v = (e.target as HTMLSelectElement).value;
                          if (v === "__custom__") runHostAction("openProbeWizard");
                          else if (v === "auto") void selectProbe("auto", "");
                          else {
                            const hit = snap.probes.find((item) => item.id === v);
                            if (hit) void selectProbe(hit.kind, hit.selector);
                          }
                        }}
                      >
                        <option value="auto">{lInfo("Auto-detect", "自动识别")}</option>
                        {snap.probes.map((pr) => (
                          <option key={pr.id} value={pr.id}>
                            {pr.label}
                          </option>
                        ))}
                        {customProbe && <option value={currentProbeId}>{customProbe}</option>}
                        <option value="__custom__">
                          {lInfo("Remote address or custom DLL…", "远程地址或自定义 DLL…")}
                        </option>
                      </select>
                      <IconBtn
                        icon={KIT_ICONS.refresh}
                        title={lInfo("Rescan local USB probes", "重新扫描本机 USB 探针")}
                        onClick={() => void refreshProbes(false).then(() => fetchAll(false))}
                      />
                      <IconBtn
                        icon={KIT_ICONS.lan}
                        active={snap.probesScannedLan}
                        title={lInfo("Scan LAN for XR-DAP probes", "扫描局域网 XR-DAP 探针")}
                        onClick={() => void refreshProbes(true).then(() => fetchAll(false))}
                      />
                    </div>
                  </div>

                  <div class="hi-kv-row">
                    <div class="hi-kv-label trunc">{lInfo("Device", "芯片")}</div>
                    <button
                      type="button"
                      class="hi-picker-btn"
                      onClick={() => runHostAction("openDevicePicker")}
                    >
                      <span class="ui-row" style="flex:1 1 auto;gap:5px">
                        <KitIcon path={KIT_ICONS.chip} size={13} />
                        <span class="mono trunc">
                          {p?.device || lInfo("Select target MCU…", "选择目标 MCU…")}
                        </span>
                      </span>
                      {snap.target?.core && (
                        <span class="muted trunc hi-picker-meta">{snap.target.core}</span>
                      )}
                      <KitIcon path={KIT_ICONS.chevronDown} size={12} />
                    </button>
                  </div>

                  <div class="hi-kv-row">
                    <div class="hi-kv-label">ELF</div>
                    <div class="ui-row" style="gap:4px">
                      <select
                        class="ui-select mono"
                        style="flex:1 1 0"
                        aria-label="ELF"
                        value={currentElf}
                        onChange={(e) => {
                          const v = (e.target as HTMLSelectElement).value;
                          if (v === "__browse__") {
                            void pickPathInHost("elf").then(
                              (picked) => picked && void patchProject({ elf: picked }),
                            );
                          } else if (v) void patchProject({ elf: v });
                        }}
                      >
                        {currentElf ? (
                          <option value={currentElf}>
                            {(elfs.find((e) => e.path === currentElf)?.relPath ??
                              currentElf.split(/[\\/]/).slice(-2).join("/")) +
                              (!p?.elfExists
                                ? ` (${lInfo("Missing", "不存在")})`
                                : formatAge(p?.elfMtimeMs)
                                  ? ` (${formatAge(p?.elfMtimeMs)})`
                                  : "")}
                          </option>
                        ) : elfs.length === 0 ? (
                          <option value="">{lInfo("No ARM ELF found", "未找到 ARM ELF")}</option>
                        ) : null}
                        {elfs
                          .filter((item) => item.path !== currentElf)
                          .map((item) => (
                            <option key={item.path} value={item.path}>
                              {item.relPath}
                              {formatAge(item.mtimeMs) ? ` (${formatAge(item.mtimeMs)})` : ""}
                            </option>
                          ))}
                        <option value="__browse__">
                          {lInfo("Browse ELF file…", "浏览选择 ELF 文件…")}
                        </option>
                      </select>
                      <IconBtn
                        icon={KIT_ICONS.build}
                        title={lInfo("Build & Reload", "编译并热重载")}
                        onClick={() => runHostAction("buildAndReload")}
                      />
                    </div>
                  </div>

                  <div class="hi-kv-row">
                    <div class="hi-kv-label">SWD</div>
                    <select
                      class="ui-select mono"
                      aria-label="SWD"
                      value={String(curSpeed)}
                      onChange={(e) => {
                        const raw = (e.target as HTMLSelectElement).value;
                        void patchProject({ speed: raw === "auto" ? "auto" : Number(raw) });
                      }}
                    >
                      {SPEED_OPTIONS.map(([label, val]) => (
                        <option key={String(val)} value={String(val)}>
                          {val === "auto" ? lInfo("Auto", "自动") : label}
                        </option>
                      ))}
                      {typeof curSpeed === "number" &&
                        curSpeed > 0 &&
                        !SPEED_OPTIONS.some(([, v]) => v === curSpeed) && (
                          <option value={String(curSpeed)}>
                            {curSpeed >= 1000 ? `${curSpeed / 1000} MHz` : `${curSpeed} kHz`}
                          </option>
                        )}
                    </select>
                  </div>

                  <div class="hi-kv-row">
                    <div class="hi-kv-label trunc">{lInfo("Flash", "烧录")}</div>
                    <div class="ui-col" style="gap:3px">
                      <Segmented
                        class="hi-flash-seg"
                        value={flashMode}
                        onChange={(mode) => void patchProject({ flash: mode })}
                        options={[
                          ["changed", lInfo("Changed", "按需")],
                          ["always", lInfo("Always", "总是")],
                          ["never", lInfo("Skip", "跳过")],
                        ]}
                      />
                      <div class="muted" style="font-size:10.5px">
                        {flashMode === "always"
                          ? lInfo(
                              "Flash on launch: erase & flash every session",
                              "每次启动均全量擦写烧录",
                            )
                          : flashMode === "never"
                            ? lInfo(
                                "Flash on launch: skip flashing (keep existing firmware)",
                                "跳过烧录（保留芯片内现有固件）",
                              )
                            : lInfo(
                                "Flash on launch: changed sectors only",
                                "仅差分烧录发生变化的扇区",
                              )}
                      </div>
                    </div>
                  </div>

                  <div class="hi-kv-row">
                    <div class="hi-kv-label trunc">{lInfo("Debug", "调试")}</div>
                    <div class="ui-row" style="flex-wrap:wrap;gap:6px 12px;padding-top:2px">
                      {(
                        [
                          ["runToMain", "Run to main", "运行至 main", p?.runToMain ?? true],
                          [
                            "maskInterruptsOnStep",
                            "Mask IRQ on step",
                            "单步屏蔽中断",
                            p?.maskInterruptsOnStep ?? true,
                          ],
                          ["vectorCatch", "Fault catch", "硬件异常捕获", p?.vectorCatch ?? true],
                        ] as const
                      ).map(([key, en, zh, checked]) => (
                        <label key={key} class="ui-check">
                          <input
                            type="checkbox"
                            checked={checked}
                            onChange={(e) =>
                              void patchProject({ [key]: (e.target as HTMLInputElement).checked })
                            }
                          />
                          <span>{lInfo(en, zh)}</span>
                        </label>
                      ))}
                    </div>
                  </div>
                </div>
              </section>

              <section class="hi-pane">
                <div
                  class="ui-row"
                  style="justify-content:space-between;flex-wrap:wrap;margin-bottom:8px"
                >
                  <span class="hi-pane-title" style="margin:0">
                    {lInfo("Memory regions", "内存占用")}
                  </span>
                  <span class="muted" style="font-size:11px">
                    {lInfo("Select a region to open Memory Map", "点击分区查看符号级内存 Map")}
                  </span>
                </div>
                <div class="ui-col" style="gap:8px">
                  {primaryRegions.length === 0 ? (
                    <div class="muted">
                      {lInfo(
                        "Build firmware to inspect Flash and RAM usage.",
                        "编译固件后即可查看 Flash 与 RAM 占用。",
                      )}
                    </div>
                  ) : (
                    primaryRegions.map((r) => (
                      <RegionOccupancyBar
                        key={r.name}
                        name={r.name}
                        kind={r.kind}
                        usedBytes={r.usedBytes}
                        size={r.size}
                        delta={regionDelta(r.name, r.usedBytes, snap.previousBuild)}
                        pctDigits={0}
                        onClick={() => {
                          setRegionFilter(r.name);
                          setActiveView("memmap");
                        }}
                      />
                    ))
                  )}
                </div>

                <div class="hi-subblock">
                  <div class="muted" style="font-size:11.5px;margin-bottom:5px">
                    {lInfo("Freeze on halt", "停机冻结")}
                  </div>
                  <FreezePickerStrip
                    available={snap.target?.overlay?.freeze ?? []}
                    selected={p?.freezeOnHalt ?? []}
                    hasOverlay={Boolean(snap.target?.overlay)}
                    onChange={(peripherals) => void patchProject({ freezeOnHalt: peripherals })}
                  />
                </div>

                <div class="ui-row hi-subblock" style="flex-wrap:wrap;gap:14px;font-size:11.5px">
                  <span>
                    <span class="muted">{lInfo("Overlay", "芯片支持")}</span>{" "}
                    <span class="mono">{snap.target?.overlay?.family ?? lInfo("None", "无")}</span>
                  </span>
                  <span title={snap.svdResolvedPath ?? undefined}>
                    <span class="muted">SVD</span>{" "}
                    {snap.svdStatus === "configured"
                      ? lInfo("Configured", "已配置")
                      : snap.svdStatus === "cached"
                        ? lInfo("Cached", "已缓存")
                        : lInfo("Not cached", "未缓存")}
                  </span>
                  {snap.svdStatus === "missing" && p?.device && (
                    <button
                      type="button"
                      class="ui-btn"
                      onClick={() => {
                        if (embedded) runHostAction("fetchSvd");
                        else if (p.device) {
                          void client
                            .call<{ ok?: boolean; path?: string | null }>("svd.fetch", {
                              device: p.device,
                            })
                            .then((r) => {
                              showToast(
                                r.ok && r.path ? `Cached SVD: ${r.path}` : "No official SVD found",
                                r.ok ? "ok" : "error",
                              );
                              return fetchAll(false);
                            })
                            .catch((e) =>
                              showToast(e instanceof Error ? e.message : String(e), "error"),
                            );
                        }
                      }}
                    >
                      <KitIcon path={KIT_ICONS.download} size={12} />
                      {lInfo("Fetch SVD", "拉取 SVD")}
                    </button>
                  )}
                </div>
              </section>
            </div>

            <InfoDisclosures snap={snap} onValidatePack={validatePack} />
          </div>
        )}
      </main>

      {pulseOpen && snap && (
        <div
          ref={pulsePopRef}
          class="ui-pop ui-col hi-session-pop"
          style={{ left: `${pulsePos.left}px`, top: `${pulsePos.top}px` }}
        >
          <SessionDetails s={snap.session} />
        </div>
      )}
    </>
  );
}
