/**
 * Single unified daemon WebSocket transport for Info & Memory Map.
 * Works identically in browsers, SPA Workbench, VS Code Activity Bar, and other IDEs
 * via Host Bridge Contract v1 (`../../core/hostBridge`).
 */

import { Client } from "../../client";
import {
  type HostActionName,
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

interface ProbeListReply {
  probes?: Array<{
    kind: string;
    selector: string;
    transport?: string;
    product?: string;
    serial?: string | null;
    ambiguous?: boolean;
  }>;
}

const HOST_ACTIONS = new Set<HostActionName>([
  "openProbeWizard",
  "openDevicePicker",
  "openConfigureWizard",
  "openServeLog",
  "copyDiagnostics",
  "buildAndReload",
]);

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

function mapProbes(reply: ProbeListReply | null): ProbeInventoryItem[] {
  return (reply?.probes ?? [])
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
  const toast = (message: string, tone: "ok" | "error" = "ok") =>
    emit({ type: "toast", data: { message, canUndo: false, tone } });

  let workspaceOverride: string | null = null;
  let currentWorkspace: string | null = null;
  let currentDevice: string | null = null;
  let cachedProbes: ProbeInventoryItem[] = [];
  let scannedLan = false;
  let lastPackValidation: PackValidationResultDto | null = null;

  const refreshProbes = async (lan: boolean) => {
    try {
      cachedProbes = mapProbes(
        await client.call<ProbeListReply>("probe.list", { includeLan: lan }),
      );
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
                {
                  device: dev,
                  ...(project?.svd ? { configured: project.svd } : {}),
                },
              )
              .catch(() => null)
          : null,
      ]);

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
        session: {
          connected: Boolean(status?.connected),
          daemonOnline: Boolean(status),
          state: status?.state ?? "idle",
          probeKind: status?.probeKind ?? null,
          device: status?.device ?? null,
          speedKhz: status?.speedKhz ?? null,
          rateHz: status?.rateHz ?? null,
          capabilities: status?.capabilities ?? null,
          paths,
        },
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

  const patchProject = async (project: Record<string, unknown>) => {
    if (!currentWorkspace) return toast("No workspace active", "error");
    try {
      const res = await client.call<{ wroteFile?: string | null }>("project.patch", {
        dir: currentWorkspace,
        project,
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
    if (msg.type === "haltd:refresh") void fetchAll(false);
    else if (msg.type === "haltd:info-view") emit({ type: "view", view: msg.view });
    else if (msg.type === "haltd:set-workspace" && msg.workspace) {
      workspaceOverride = msg.workspace;
      void fetchAll(false);
    }
  });
  if (ownedClient) client.connect();

  return {
    isStandalone: !embedded,
    hideNav: options?.hideNav,
    dispose: () => {
      offConn();
      offHost();
      listeners.clear();
    },
    post: (msg) => {
      if (HOST_ACTIONS.has(msg.type as HostActionName)) {
        runHostAction(msg.type as HostActionName);
        return;
      }
      switch (msg.type) {
        case "ready":
        case "refreshAll":
          void fetchAll(true);
          break;
        case "refreshProbes":
          void refreshProbes(msg.lan).then(() => fetchAll(false));
          break;
        case "selectProbe":
          if (!currentWorkspace) return toast("No workspace active", "error");
          void client
            .call<{ applied?: boolean }>("probe.select", {
              dir: currentWorkspace,
              kind: msg.kind,
              selector: msg.kind === "auto" ? "" : msg.selector,
            })
            .then((r) => {
              if (r.applied) toast("Synced to .haltd/local.yaml");
              return fetchAll(false);
            })
            .catch((e) => toast(e instanceof Error ? e.message : String(e), "error"));
          break;
        case "selectElf":
          void patchProject({ elf: msg.path });
          break;
        case "browseElf":
          void pickPathInHost("elf").then((picked) => picked && void patchProject({ elf: picked }));
          break;
        case "setSpeed":
          void patchProject({ speed: msg.speed });
          break;
        case "setFlash":
          void patchProject({ flash: msg.flash });
          break;
        case "setDebugFlag":
          void patchProject({ [msg.key]: msg.value });
          break;
        case "setFreezeOnHalt":
          void patchProject({ freezeOnHalt: msg.peripherals });
          break;
        case "fetchSvd":
          if (embedded) runHostAction("fetchSvd");
          else if (currentDevice) {
            void client
              .call<{ ok?: boolean; path?: string | null }>("svd.fetch", { device: currentDevice })
              .then((r) => {
                toast(
                  r.ok && r.path ? `Cached SVD: ${r.path}` : "No official SVD found",
                  r.ok ? "ok" : "error",
                );
                return fetchAll(false);
              })
              .catch((e) => toast(e instanceof Error ? e.message : String(e), "error"));
          }
          break;
        case "openYaml":
          runHostAction("openYaml", { which: msg.which });
          break;
        case "jumpToSource":
          openSourceInHost(msg.file, msg.line ?? undefined);
          break;
        case "addToLiveWatch":
          if (options?.onAddToLiveWatch && !embedded) options.onAddToLiveWatch(msg.expr);
          else if (!runHostAction("addToLiveWatch", { expr: msg.expr })) {
            const url = new URL("/watch", location.origin);
            url.searchParams.set("expr", msg.expr);
            window.open(url.toString(), "_blank", "noopener");
          }
          break;
        case "validatePack":
          void client
            .call<PackValidationResultDto>("pack.validate", { manifestPath: msg.path })
            .then((res) => {
              lastPackValidation = res;
              return fetchAll(false);
            })
            .catch((e) => {
              lastPackValidation = {
                ok: false,
                path: msg.path,
                error: e instanceof Error ? e.message : String(e),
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
