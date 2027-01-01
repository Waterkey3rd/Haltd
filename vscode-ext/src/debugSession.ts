import { randomBytes } from "node:crypto";
import { execFile } from "child_process";
import * as fs from "fs";
import * as os from "os";
import * as path from "path";
import * as vscode from "vscode";
import { parseTuneBounds } from "./brokerSession";
import {
  type ChannelConfig,
  ensuredBuildId,
  formatLaunchOutcomeError,
  resolveAdapterExecutable,
  resolveChannelConfig,
} from "./channelConfig";
import type { DataClient } from "./dataClient";
import type { PeripheralsView } from "./debugViews";
import type { DeviceCatalog } from "./deviceAssist";
import type { DiagnosticsManager } from "./errors";
import { discoverWorkspaceProject } from "./projectConfigClient";
import { provideWizardConfigurations } from "./projectSetup";
import type { BrokerStatus } from "./shared/protocol";
import type { SvdCacheManager } from "./svdCache";

export const DEBUG_TYPE = "haltd";
export const isDebugSessionActive = () => vscode.debug.activeDebugSession?.type === DEBUG_TYPE;
export const primaryWorkspaceRoot = () => vscode.workspace.workspaceFolders?.[0]?.uri.fsPath;

export function adapterPath(extensionPath: string): string {
  const configured = vscode.workspace.getConfiguration("haltd").get<string>("path", "haltd");
  return resolveAdapterExecutable(process.platform, configured, extensionPath, os.homedir(), (c) =>
    fs.existsSync(c),
  );
}

export function runEnsureDaemon(
  extensionPath: string,
  channel: ChannelConfig = resolveChannelConfig(),
): Promise<string> {
  return new Promise<string>((resolve, reject) => {
    execFile(
      adapterPath(extensionPath),
      channel.serveEnsureArgs,
      // Allow the CLI to wait for a legacy daemon’s 30s idle exit before launch.
      { timeout: 50000 },
      (err, stdout, stderr) => {
        if (err) {
          reject(
            new Error(
              formatLaunchOutcomeError(
                stdout,
                stderr.trim() || err.message || "failed to start haltd daemon",
              ),
            ),
          );
          return;
        }
        resolve(stdout);
      },
    );
  }).then(ensuredBuildId);
}

export class AdapterFactory implements vscode.DebugAdapterDescriptorFactory {
  constructor(
    private readonly extensionPath: string,
    private readonly channel: ChannelConfig = resolveChannelConfig(),
  ) {}
  createDebugAdapterDescriptor(): vscode.DebugAdapterDescriptor {
    return new vscode.DebugAdapterExecutable(adapterPath(this.extensionPath), this.channel.dapArgs);
  }
}

export class ConfigurationProvider implements vscode.DebugConfigurationProvider {
  constructor(
    private readonly diagnostics: DiagnosticsManager,
    private readonly catalog: DeviceCatalog,
    private readonly svdCache: SvdCacheManager,
    private readonly peripherals: PeripheralsView,
    private readonly client: DataClient,
    private readonly getAdapterPath: () => string,
  ) {}

  provideDebugConfigurations(folder: vscode.WorkspaceFolder | undefined) {
    return provideWizardConfigurations(
      folder,
      this.catalog,
      this.svdCache,
      (msg) => this.diagnostics.logInfo(msg),
      this.getAdapterPath,
      this.client,
    );
  }

  resolveDebugConfiguration(
    folder: vscode.WorkspaceFolder | undefined,
    configuration: vscode.DebugConfiguration,
  ): vscode.DebugConfiguration {
    if (folder) {
      configuration.workspaceFolder ??= folder.uri.fsPath;
      configuration.project ??= path.join(folder.uri.fsPath, ".haltd", "project.yaml");
    }
    if (configuration.rtosThreadView === undefined) {
      configuration.rtosThreadView = vscode.workspace
        .getConfiguration("haltd", folder?.uri)
        .get<string>("rtos.threadView", "currentOnly");
    }
    return configuration;
  }

  async resolveDebugConfigurationWithSubstitutedVariables(
    folder: vscode.WorkspaceFolder | undefined,
    configuration: vscode.DebugConfiguration,
  ): Promise<vscode.DebugConfiguration | undefined> {
    const wsRoot =
      folder?.uri.fsPath ??
      (typeof configuration.workspaceFolder === "string" && configuration.workspaceFolder.trim()
        ? configuration.workspaceFolder.trim()
        : undefined);
    const yamlCfg = wsRoot
      ? await discoverWorkspaceProject(wsRoot, this.client, this.getAdapterPath)
      : null;
    const pick = (key: "device" | "elf" | "svd") =>
      typeof configuration[key] === "string" && configuration[key].trim()
        ? configuration[key].trim()
        : (yamlCfg?.[key] ?? undefined);
    const [effectiveDevice, effectiveElf, effectiveSvd] = [
      pick("device"),
      pick("elf"),
      pick("svd"),
    ];
    if (
      !this.diagnostics.preflightLaunch({
        ...configuration,
        ...(effectiveDevice ? { device: effectiveDevice } : {}),
        ...(effectiveElf ? { elf: effectiveElf } : {}),
        ...(effectiveSvd ? { svd: effectiveSvd } : {}),
      })
    ) {
      return undefined;
    }

    if (!effectiveSvd && effectiveDevice) {
      const localSvd = await this.svdCache.resolveLocal(effectiveDevice);
      if (localSvd) {
        configuration.svd = localSvd;
        this.diagnostics.logInfo(`Using cached/local SVD for ${effectiveDevice}: ${localSvd}`);
      } else if (this.svdCache.autoDownloadEnabled()) {
        void this.svdCache.ensureForDevice(effectiveDevice).then(async (fetchedPath) => {
          const active = vscode.debug.activeDebugSession;
          if (!fetchedPath || active?.type !== DEBUG_TYPE) return;
          await active.customRequest("haltd/reloadSvd", { path: fetchedPath }).then(
            () => {
              this.peripherals.refresh();
              this.diagnostics.logInfo(
                `Hot-loaded fetched SVD for ${effectiveDevice}: ${fetchedPath}`,
              );
            },
            () => {},
          );
        });
      }
    }
    // Per-launch, in memory only. Never accept a reusable secret from launch.json.
    configuration.webControl =
      vscode.workspace.isTrusted && configuration.webControl !== false
        ? randomBytes(32).toString("hex")
        : false;
    return configuration;
  }
}

async function submitIfSameGeneration(
  session: vscode.DebugSession,
  status: BrokerStatus,
  command: string,
  args: Record<string, unknown>,
  approved: boolean,
  expectedKind: string,
): Promise<void> {
  const current = await session.customRequest("haltd/brokerStatus");
  if (current.sessionId !== status.sessionId || current.generation !== status.generation) return;
  const reply = await session.customRequest(command, args);
  if (approved && reply.outcome.kind !== expectedKind) {
    void vscode.window.showWarningMessage(
      `Haltd: ${reply.outcome.detail ?? reply.outcome.reason ?? reply.outcome.kind}`,
    );
  }
}

export async function reviewPreviewControl(
  session: vscode.DebugSession,
  status: BrokerStatus,
  request: BrokerStatus["pendingApprovals"][number],
): Promise<void> {
  const allow = vscode.l10n.t("Approve once");
  const approved =
    (await vscode.window.showWarningMessage(
      vscode.l10n.t("Haltd: allow {0} on the current target?", request.intent),
      {
        modal: true,
        detail: vscode.l10n.t(
          "Request #{0} from {1}: {2}",
          String(request.approvalId),
          request.requester.role,
          request.requester.id,
        ),
      },
      allow,
    )) === allow;
  await submitIfSameGeneration(
    session,
    status,
    "haltd/decideApproval",
    { approvalId: request.approvalId, approve: approved },
    approved,
    "control_executed",
  );
}

export async function reviewPreviewParameter(
  session: vscode.DebugSession,
  status: BrokerStatus,
  proposal: NonNullable<BrokerStatus["pendingParams"]>[number],
): Promise<void> {
  const approve = vscode.l10n.t("Grant access");
  const choice = await vscode.window.showWarningMessage(
    vscode.l10n.t("Allow tuning {0} on the current target?", proposal.symbol),
    {
      modal: true,
      detail: vscode.l10n.t(
        "Request #{0} from {1}: {2} (f{3}) → {4}. Granting does not write.",
        String(proposal.ticket),
        proposal.granteeId,
        proposal.addr,
        String(proposal.sizeBytes * 8),
        String(proposal.value),
      ),
    },
    approve,
  );
  const bounds =
    choice === approve
      ? await vscode.window.showInputBox({
          title: vscode.l10n.t(
            "Grant {0}: min, max, minimum interval (ms), lifetime (s)",
            proposal.symbol,
          ),
          value: `${proposal.value}, ${proposal.value}, 250, 30`,
          validateInput: (raw) =>
            parseTuneBounds(raw, proposal.value)
              ? undefined
              : vscode.l10n.t(
                  "Enter bounds containing the requested value and two positive durations.",
                ),
        })
      : undefined;
  const spec = bounds && parseTuneBounds(bounds, proposal.value);
  await submitIfSameGeneration(
    session,
    status,
    "haltd/grantParam",
    spec
      ? { ticket: proposal.ticket, approve: true, ...spec }
      : { ticket: proposal.ticket, approve: false },
    Boolean(spec),
    "param_granted",
  );
}

export async function reviewPreviewTool(
  session: vscode.DebugSession,
  status: BrokerStatus,
  request: NonNullable<BrokerStatus["pendingToolApprovals"]>[number],
): Promise<void> {
  const approve = vscode.l10n.t("Approve & Start Tool");
  const approved =
    (await vscode.window.showWarningMessage(
      vscode.l10n.t("Haltd: allow controlled tool {0} on {1}?", request.toolId, request.symbol),
      {
        modal: true,
        detail: vscode.l10n.t(
          "Request #{0} from {1} ({2}): {3} ({4}) in [{5}, {6}], max {7} steps, safe restore: {8}. Reason: {9}",
          String(request.approvalId),
          request.requester.role,
          request.requester.id,
          request.addr,
          request.typeName,
          String(request.minValue),
          String(request.maxValue),
          String(request.maxSteps),
          request.safeRestoreValue !== null
            ? String(request.safeRestoreValue)
            : vscode.l10n.t("None"),
          request.reason,
        ),
      },
      approve,
    )) === approve;
  await submitIfSameGeneration(
    session,
    status,
    "haltd/toolDecide",
    {
      approvalId: request.approvalId,
      approve: approved,
      ...(approved ? {} : { reason: "Denied by DAP operator" }),
    },
    approved,
    "transaction_started",
  );
}
