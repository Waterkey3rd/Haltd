/**
 * Single unified daemon WebSocket transport for Info & Memory Map.
 *
 * Replaces the legacy dual `acquireVsCodeApi()` + WS transport. Works identically
 * in standalone browsers, the SPA Workbench, VS Code Activity Bar, and other IDEs
 * via `Host Bridge Contract v1` (`../../core/hostBridge`).
 */

import { Client } from "../../client";
import {
  isEmbeddedInIdeHost,
  openSourceInHost,
  pickPathInHost,
  runHostAction,
  subscribeHostCommands,
} from "../../core/hostBridge";
import type { ElfMemoryMap, PathsInfo, ProjectSummary, TargetDescription } from "../../protocol";
import type {
  InfoHostMessage,
  InfoSnapshot,
  InfoWebviewMessage,
  MemoryBuildBaseline,
  PackSupportMatrixDto,
  PackValidationResultDto,
  ProbeInventoryItem,
  SessionPulse,
} from "../../shared/infoProtocol";
import { buildBaselineFromMap } from "./core";

export interface InfoTransport {
  readonly isStandalone: boolean;
  readonly hideNav?: boolean;
  post(msg: InfoWebviewMessage): void;
  onMessage(listener: (msg: InfoHostMessage) => void): () => void;
  dispose?(): void;
}

export interface WsInfoTransportOptions {
  client?: Client;
  getWorkspace?: () => string | null;
  onAddToLiveWatch?: (expr: string) => void;
  hideNav?: boolean;
}

interface ProbeListRpcReply {
  probes?: Array<{
    kind: string;
    selector: string;
    transport?: string;
    product?: string;
    serial?: string | null;
    ambiguous?: boolean;
  }>;
}

interface SvdResolveRpcReply {
  status: "configured" | "cached" | "missing";
  path: string | null;
}

const BASELINE_STORAGE_PREFIX = "haltd.info.baseline.v1:";

function resolvePreviousBuild(
  root: string | null,
  map: ElfMemoryMap | null,
  elfMtimeMs: number | null,
): MemoryBuildBaseline | null {
  if (!root) return null;
  const key = `${BASELINE_STORAGE_PREFIX}${root}`;
  try {
    const raw = localStorage.getItem(key);
    const stored = raw
      ? (JSON.parse(raw) as {
          previous: MemoryBuildBaseline | null;
          current: MemoryBuildBaseline | null;
        })
      : null;
    if (!map) return stored?.previous ?? null;
    const nextCurrent = buildBaselineFromMap(map, elfMtimeMs, root);
    if (!stored?.current) {
      localStorage.setItem(key, JSON.stringify({ previous: null, current: nextCurrent }));
      return null;
    }
    const changed =
      stored.current.elfMtimeMs !== elfMtimeMs ||
      stored.current.flashBytes !== nextCurrent.flashBytes ||
      stored.current.ramBytes !== nextCurrent.ramBytes;
    if (changed) {
      localStorage.setItem(key, JSON.stringify({ previous: stored.current, current: nextCurrent }));
      return stored.current;
    }
    return stored.previous;
  } catch {
    return null;
  }
}

function mapProbes(reply: ProbeListRpcReply | null): ProbeInventoryItem[] {
  return (reply?.probes ?? [])
    .filter((row) => !row.ambiguous)
    .map((row, idx) => {
      const selector = row.selector?.trim() || row.serial?.trim() || "";
      const kind = row.kind;
      const transport = row.transport || "usb";
      const name = row.product?.trim() || kind.toUpperCase();
      const label = selector ? `${name} (${selector})` : name;
      return {
        id: `${kind}:${selector || idx}`,
        kind,
        selector,
        label: transport === "tcp" ? `${label} [LAN]` : label,
        transport,
        serial: row.serial ?? null,
      };
    });
}

export function createInfoTransport(options?: WsInfoTransportOptions): InfoTransport {
  const ownedClient = !options?.client;
  const client = options?.client ?? new Client();
  const embedded = isEmbeddedInIdeHost();
  const listeners = new Set<(msg: InfoHostMessage) => void>();
  const emit = (msg: InfoHostMessage) => {
    for (const l of listeners) l(msg);
  };

  let workspaceOverride: string | null = null;
  let currentWorkspace: string | null = null;
  let currentDevice: string | null = null;
  let cachedProbes: ProbeInventoryItem[] = [];
  let scannedLan = false;
  let lastPackValidation: PackValidationResultDto | null = null;

  const toast = (message: string, tone: "ok" | "error" = "ok") =>
    emit({ type: "toast", data: { message, canUndo: false, tone } });

  const refreshProbes = async (lan: boolean) => {
    try {
      const reply = await client.call<ProbeListRpcReply>("probe.list", { includeLan: lan });
      cachedProbes = mapProbes(reply);
      scannedLan = lan;
    } catch {
      // Keep previous probe inventory
    }
  };

  const fetchAll = async (scanProbes = false) => {
    if (!client.isConnected) return;
    try {
      if (scanProbes) await refreshProbes(false);
      const [status, paths, previewPackMatrix] = await Promise.all([
        client
          .call<{
            connected?: boolean;
            state?: string;
            probeKind?: string | null;
            device?: string | null;
            speedKhz?: number | null;
            rateHz?: number | null;
            workspace?: string | null;
            capabilities?: SessionPulse["capabilities"];
          }>("session.status")
          .catch(() => null),
        client.call<PathsInfo>("paths.info").catch(() => null),
        client.call<PackSupportMatrixDto>("pack.matrix").catch(() => null),
      ]);
      const ws =
        workspaceOverride ||
        options?.getWorkspace?.()?.trim() ||
        new URLSearchParams(window.location.search).get("workspace")?.trim() ||
        status?.workspace ||
        null;
      currentWorkspace = ws;
      const project = ws
        ? await client.call<ProjectSummary>("project.discover", { dir: ws }).catch(() => null)
        : null;
      const dev = project?.device ?? status?.device ?? null;
      currentDevice = dev;
      const [target, memoryMap, svd] = await Promise.all([
        dev
          ? client.call<TargetDescription>("target.describe", { device: dev }).catch(() => null)
          : Promise.resolve(null),
        ws || project?.elf
          ? client
              .call<ElfMemoryMap>("symbols.memoryMap", {
                ...(ws ? { workspace: ws } : {}),
                ...(project?.elf ? { elf: project.elf } : {}),
                ...(dev ? { device: dev } : {}),
              })
              .catch(() => null)
          : Promise.resolve(null),
        dev
          ? client
              .call<SvdResolveRpcReply>("svd.resolve", {
                device: dev,
                ...(project?.svd ? { configured: project.svd } : {}),
              })
              .catch(() => null)
          : Promise.resolve(null),
      ]);

      const session: SessionPulse = {
        connected: Boolean(status?.connected),
        daemonOnline: Boolean(status),
        state: status?.state ?? "idle",
        probeKind: status?.probeKind ?? null,
        device: status?.device ?? null,
        speedKhz: status?.speedKhz ?? null,
        rateHz: status?.rateHz ?? null,
        capabilities: status?.capabilities ?? null,
        paths,
      };

      const snapshot: InfoSnapshot = {
        locale:
          new URLSearchParams(window.location.search).get("lang") || navigator.language || "en",
        workspaceName: ws ? (ws.split(/[\\/]/).pop() ?? ws) : null,
        workspaceRoot: ws,
        project,
        target,
        memoryMap,
        previousBuild: resolvePreviousBuild(ws, memoryMap, project?.elfMtimeMs ?? null),
        probes: cachedProbes,
        probesScannedLan: scannedLan,
        svdStatus: svd?.status ?? (project?.svd ? "configured" : "missing"),
        svdResolvedPath: svd?.path ?? project?.svd ?? null,
        session,
        loadingProbes: false,
        loadingMap: false,
        error: null,
        previewPackMatrix,
        previewPackValidation: lastPackValidation,
      };
      emit({ type: "snapshot", data: snapshot });
    } catch (err) {
      toast(err instanceof Error ? err.message : String(err), "error");
    }
  };

  const patchProject = async (payload: {
    project?: Record<string, unknown>;
    local?: Record<string, unknown>;
  }) => {
    if (!currentWorkspace) {
      toast("No workspace active", "error");
      return;
    }
    try {
      const res = await client.call<{ wroteFile?: string | null }>("project.patch", {
        dir: currentWorkspace,
        ...payload,
      });
      if (res.wroteFile) {
        toast(
          res.wroteFile === "local"
            ? "Synced to .haltd/local.yaml"
            : "Synced to .haltd/project.yaml",
        );
      }
      await fetchAll(false);
    } catch (err) {
      toast(err instanceof Error ? err.message : String(err), "error");
    }
  };

  const offConn = client.subscribeConnection((ok) => {
    if (ok) void fetchAll(true);
  });
  const offHost = subscribeHostCommands((msg) => {
    if (msg.type === "haltd:refresh") {
      void fetchAll(false);
    } else if (msg.type === "haltd:info-view") {
      emit({ type: "view", view: msg.view });
    } else if (msg.type === "haltd:set-workspace" && msg.workspace) {
      workspaceOverride = msg.workspace;
      void fetchAll(false);
    }
  });

  if (ownedClient) {
    client.connect();
  }

  return {
    isStandalone: !embedded,
    hideNav: options?.hideNav,
    dispose: () => {
      offConn();
      offHost();
      listeners.clear();
    },
    post: (msg) => {
      switch (msg.type) {
        case "ready":
        case "refreshAll":
          void fetchAll(true);
          break;
        case "refreshProbes":
          void refreshProbes(msg.lan).then(() => fetchAll(false));
          break;
        case "selectProbe":
          if (!currentWorkspace) {
            toast("No workspace active", "error");
            break;
          }
          void client
            .call<{ applied?: boolean }>("probe.select", {
              dir: currentWorkspace,
              kind: msg.kind,
              selector: msg.kind === "auto" ? "" : msg.selector,
            })
            .then((res) => {
              if (res.applied) toast("Synced to .haltd/local.yaml");
              return fetchAll(false);
            })
            .catch((err) => toast(err instanceof Error ? err.message : String(err), "error"));
          break;
        case "openProbeWizard":
          runHostAction("openProbeWizard");
          break;
        case "openDevicePicker":
          runHostAction("openDevicePicker");
          break;
        case "selectElf":
          void patchProject({ project: { elf: msg.path } });
          break;
        case "browseElf":
          void pickPathInHost("elf").then((picked) => {
            if (picked) void patchProject({ project: { elf: picked } });
          });
          break;
        case "setSpeed":
          void patchProject({ project: { speed: msg.speed } });
          break;
        case "setFlash":
          void patchProject({ project: { flash: msg.flash } });
          break;
        case "setDebugFlag":
          void patchProject({ project: { [msg.key]: msg.value } });
          break;
        case "setFreezeOnHalt":
          void patchProject({ project: { freezeOnHalt: msg.peripherals } });
          break;
        case "fetchSvd":
          if (embedded) {
            runHostAction("fetchSvd");
          } else if (currentDevice) {
            void client
              .call<{ ok?: boolean; path?: string | null }>("svd.fetch", { device: currentDevice })
              .then((res) => {
                toast(
                  res.ok && res.path ? `Cached SVD: ${res.path}` : "No official SVD found",
                  res.ok ? "ok" : "error",
                );
                return fetchAll(false);
              })
              .catch((err) => toast(err instanceof Error ? err.message : String(err), "error"));
          }
          break;
        case "openConfigureWizard":
          runHostAction("openConfigureWizard");
          break;
        case "openYaml":
          runHostAction("openYaml", { which: msg.which });
          break;
        case "openServeLog":
          runHostAction("openServeLog");
          break;
        case "copyDiagnostics":
          runHostAction("copyDiagnostics");
          break;
        case "buildAndReload":
          runHostAction("buildAndReload");
          break;
        case "jumpToSource":
          openSourceInHost(msg.file, msg.line ?? undefined);
          break;
        case "addToLiveWatch": {
          if (options?.onAddToLiveWatch && !embedded) {
            options.onAddToLiveWatch(msg.expr);
            break;
          }
          if (runHostAction("addToLiveWatch", { expr: msg.expr })) break;
          const url = new URL("/watch", location.origin);
          url.searchParams.set("expr", msg.expr);
          window.open(url.toString(), "_blank", "noopener");
          break;
        }
        case "validatePack":
          void client
            .call<PackValidationResultDto>("pack.validate", { manifestPath: msg.path })
            .then((res) => {
              lastPackValidation = res;
              return fetchAll(false);
            })
            .catch((err) => {
              lastPackValidation = {
                ok: false,
                path: msg.path,
                error: err instanceof Error ? err.message : String(err),
              };
              void fetchAll(false);
            });
          break;
      }
    },
    onMessage: (listener) => {
      listeners.add(listener);
      return () => listeners.delete(listener);
    },
  };
}
