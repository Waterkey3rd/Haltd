/**
 * Unified Info & Memory Map view talking directly to the daemon `Client` WebSocket.
 */

import { useCallback, useEffect, useRef, useState } from "preact/hooks";
import type { Client } from "../../client";
import {
  isEmbeddedInIdeHost,
  openSourceInHost,
  pickPathInHost,
  runHostAction,
  subscribeHostCommands,
} from "../../core/hostBridge";
import { KitIcon } from "../../kit/ui";
import type { ElfMemoryMap, PathsInfo, ProjectSummary, TargetDescription } from "../../protocol";
import {
  buildBaselineFromMap,
  type MemoryBuildBaseline,
  matchSelectedProbeId,
  type ProbeInventoryItem,
  regionDelta,
} from "./core";
import {
  FreezePickerStrip,
  INFO_ICONS,
  InfoDisclosures,
  lInfo,
  PackMatrixSection,
  SessionDetails,
} from "./InfoSections";
import {
  type InfoSnap,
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
  const toastTimerRef = useRef<number | undefined>(undefined);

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

  useEffect(() => {
    if (!pulseOpen) return;
    const onDown = (e: MouseEvent) => {
      const target = e.target as Node | null;
      if (!pulsePopRef.current?.contains(target) && !pulseBtnRef.current?.contains(target)) {
        setPulseOpen(false);
      }
    };
    document.addEventListener("mousedown", onDown);
    return () => document.removeEventListener("mousedown", onDown);
  }, [pulseOpen]);

  const ws = snap?.workspaceRoot ?? null;
  const patchProject = async (project: Record<string, unknown>) => {
    if (!ws) return showToast("No workspace active", "error");
    try {
      const res = await client.call<{ wroteFile?: string | null }>("project.patch", {
        dir: ws,
        project,
      });
      if (res.wroteFile) {
        showToast(
          res.wroteFile === "local"
            ? "Synced to .haltd/local.yaml"
            : "Synced to .haltd/project.yaml",
        );
      }
      await fetchAll(false);
    } catch (err) {
      showToast(err instanceof Error ? err.message : String(err), "error");
    }
  };

  const selectProbe = async (kind: string, selector: string) => {
    if (!ws) return showToast("No workspace active", "error");
    try {
      const r = await client.call<{ applied?: boolean }>("probe.select", {
        dir: ws,
        kind,
        selector: kind === "auto" ? "" : selector,
      });
      if (r.applied) showToast("Synced to .haltd/local.yaml");
      await fetchAll(false);
    } catch (err) {
      showToast(err instanceof Error ? err.message : String(err), "error");
    }
  };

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
      <header class="hi-header">
        <nav class="hi-nav">
          {(["overview", "memmap"] as const).map((view) => (
            <button
              key={view}
              type="button"
              class={`hi-nav-tab${activeView === view ? " is-active" : ""}`}
              onClick={() => setActiveView(view)}
            >
              {view === "overview" ? lInfo("Overview", "概览") : lInfo("Memory Map", "内存 Map")}
            </button>
          ))}
        </nav>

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
          <span class="hi-mono">{pulseLabel}</span>
        </button>

        {toast && (
          <div class={`hi-toast${toast.tone === "error" ? " is-error" : ""}`}>
            <span>{toast.message}</span>
          </div>
        )}

        <div class="hi-header-actions">
          <button
            type="button"
            class="hi-icon-btn"
            title={lInfo("Refresh all", "刷新全部")}
            onClick={() => void fetchAll(true)}
          >
            <KitIcon path={INFO_ICONS.refresh} size={14} />
          </button>
          {embedded && (
            <>
              <button
                type="button"
                class="hi-icon-btn"
                title={lInfo("Configure project wizard", "一键配置向导")}
                onClick={() => runHostAction("openConfigureWizard")}
              >
                <KitIcon path={INFO_ICONS.sliders} size={14} />
              </button>
              <button
                type="button"
                class="hi-icon-btn"
                title={lInfo("Open .haltd/project.yaml", "打开 .haltd/project.yaml")}
                onClick={() => runHostAction("openYaml", { which: "project" })}
              >
                <KitIcon path={INFO_ICONS.fileCode} size={14} />
              </button>
            </>
          )}
        </div>
      </header>

      <main class="hi-main">
        {!snap?.workspaceRoot ? (
          <div class="hi-view-pane">
            <div class="hi-empty-state">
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
          <div class="hi-view-pane">
            <div class="hi-overview-grid">
              <section class="hi-pane hi-pane-controls">
                <div class="hi-pane-title">{lInfo("Target & Debug", "目标与调试")}</div>
                <div class="hi-kv-grid">
                  <div class="hi-kv-row">
                    <div class="hi-kv-label">{lInfo("Probe", "探针")}</div>
                    <div class="hi-kv-control hi-control-row">
                      <select
                        class="hi-select"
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
                      <button
                        type="button"
                        class="hi-icon-btn"
                        title={lInfo("Rescan local USB probes", "重新扫描本机 USB 探针")}
                        onClick={() => void refreshProbes(false).then(() => fetchAll(false))}
                      >
                        <KitIcon path={INFO_ICONS.refresh} size={14} class="hi-icon" />
                      </button>
                      <button
                        type="button"
                        class={`hi-icon-btn${snap.probesScannedLan ? " is-active" : ""}`}
                        title={lInfo("Scan LAN for XR-DAP probes", "扫描局域网 XR-DAP 探针")}
                        onClick={() => void refreshProbes(true).then(() => fetchAll(false))}
                      >
                        <KitIcon path={INFO_ICONS.lan} size={14} />
                      </button>
                    </div>
                  </div>

                  <div class="hi-kv-row">
                    <div class="hi-kv-label">{lInfo("Device", "芯片")}</div>
                    <div class="hi-kv-control">
                      <button
                        type="button"
                        class="hi-picker-btn"
                        onClick={() => runHostAction("openDevicePicker")}
                      >
                        <span class="hi-picker-main">
                          <KitIcon path={INFO_ICONS.chip} size={13} />
                          <span class="hi-picker-name hi-mono">
                            {p?.device || lInfo("Select target MCU…", "选择目标 MCU…")}
                          </span>
                        </span>
                        {snap.target?.core && (
                          <span class="hi-picker-meta hi-muted">{snap.target.core}</span>
                        )}
                        <KitIcon path={INFO_ICONS.chevronDown} size={12} />
                      </button>
                    </div>
                  </div>

                  <div class="hi-kv-row">
                    <div class="hi-kv-label">ELF</div>
                    <div class="hi-kv-control hi-control-row">
                      <select
                        class="hi-select hi-mono"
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
                      <button
                        type="button"
                        class="hi-icon-btn"
                        title={lInfo("Build & Reload", "编译并热重载")}
                        onClick={() => runHostAction("buildAndReload")}
                      >
                        <KitIcon path={INFO_ICONS.build} size={14} />
                      </button>
                    </div>
                  </div>

                  <div class="hi-kv-row">
                    <div class="hi-kv-label">SWD</div>
                    <div class="hi-kv-control">
                      <select
                        class="hi-select hi-mono"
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
                  </div>

                  <div class="hi-kv-row">
                    <div class="hi-kv-label">{lInfo("Flash", "烧录")}</div>
                    <div class="hi-kv-control hi-flash-block">
                      <div class="hi-segmented">
                        {(
                          [
                            ["changed", "Changed", "按需"],
                            ["always", "Always", "总是"],
                            ["never", "Skip", "跳过"],
                          ] as const
                        ).map(([mode, en, zh]) => (
                          <button
                            key={mode}
                            type="button"
                            class={`hi-seg-btn${flashMode === mode ? " is-active" : ""}`}
                            onClick={() => void patchProject({ flash: mode })}
                          >
                            {lInfo(en, zh)}
                          </button>
                        ))}
                      </div>
                      <div class="hi-field-note">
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
                    <div class="hi-kv-label">{lInfo("Debug", "调试")}</div>
                    <div class="hi-kv-control hi-flags-row">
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
                        <label key={key} class="hi-check-label">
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

              <section class="hi-pane hi-pane-telemetry">
                <div class="hi-pane-title-row">
                  <span class="hi-pane-title">{lInfo("Memory regions", "内存占用")}</span>
                  <span class="hi-muted hi-hint">
                    {lInfo("Select a region to open Memory Map", "点击分区查看符号级内存 Map")}
                  </span>
                </div>
                <div class="hi-bar-list">
                  {primaryRegions.length === 0 ? (
                    <div class="hi-muted">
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
                        className="hi-bar-row"
                        onClick={() => {
                          setRegionFilter(r.name);
                          setActiveView("memmap");
                        }}
                      />
                    ))
                  )}
                </div>

                <div class="hi-subblock">
                  <div class="hi-subblock-label">{lInfo("Freeze on halt", "停机冻结")}</div>
                  <FreezePickerStrip
                    available={snap.target?.overlay?.freeze ?? []}
                    selected={p?.freezeOnHalt ?? []}
                    hasOverlay={Boolean(snap.target?.overlay)}
                    onChange={(peripherals) => void patchProject({ freezeOnHalt: peripherals })}
                  />
                </div>

                <div class="hi-support-row">
                  <span class="hi-support-item">
                    <span class="hi-muted">{lInfo("Overlay", "芯片支持")}</span>{" "}
                    <span class="hi-mono">
                      {snap.target?.overlay?.family ?? lInfo("None", "无")}
                    </span>
                  </span>
                  <span class="hi-support-item" title={snap.svdResolvedPath ?? undefined}>
                    <span class="hi-muted">SVD</span>{" "}
                    <span>
                      {snap.svdStatus === "configured"
                        ? lInfo("Configured", "已配置")
                        : snap.svdStatus === "cached"
                          ? lInfo("Cached", "已缓存")
                          : lInfo("Not cached", "未缓存")}
                    </span>
                  </span>
                  {snap.svdStatus === "missing" && p?.device && (
                    <button
                      type="button"
                      class="hi-ghost-btn"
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
                      <KitIcon path={INFO_ICONS.download} size={12} />
                      <span>{lInfo("Fetch SVD", "拉取 SVD")}</span>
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
          class="hi-session-popover"
          style={{ left: `${pulsePos.left}px`, top: `${pulsePos.top}px` }}
        >
          <SessionDetails s={snap.session} />
        </div>
      )}
    </>
  );
}
