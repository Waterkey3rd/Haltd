import { execFile } from "child_process";
import * as fs from "fs";
import * as os from "os";
import * as path from "path";
import * as vscode from "vscode";
import {
  type ChannelConfig,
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
import type { SvdCacheManager } from "./svdCache";

export const DEBUG_TYPE = "haltd";

export function isDebugSessionActive(): boolean {
  return vscode.debug.activeDebugSession?.type === DEBUG_TYPE;
}

export function primaryWorkspaceRoot(): string | undefined {
  return vscode.workspace.workspaceFolders?.[0]?.uri.fsPath;
}

/** The configured path, then the copy packaged with the extension, then
 *  ~/.cargo/bin, which VS Code started from a desktop launcher often lacks on PATH. */
export function adapterPath(extensionPath: string): string {
  const configured = vscode.workspace.getConfiguration("haltd").get<string>("path", "haltd");
  return resolveAdapterExecutable(
    process.platform,
    configured,
    extensionPath,
    os.homedir(),
    (candidate) => fs.existsSync(candidate),
  );
}

export function runEnsureDaemon(
  extensionPath: string,
  channel: ChannelConfig = resolveChannelConfig(),
): Promise<void> {
  const exe = adapterPath(extensionPath);
  return new Promise<void>((resolve, reject) => {
    execFile(exe, channel.serveEnsureArgs, { timeout: 6000 }, (err, stdout, stderr) => {
      if (err) {
        const fallback = stderr.trim() || err.message || "failed to start haltd daemon";
        reject(new Error(formatLaunchOutcomeError(stdout, fallback)));
        return;
      }
      resolve();
    });
  });
}

/** `haltd dap` starts the background process itself when needed. */
export class AdapterFactory implements vscode.DebugAdapterDescriptorFactory {
  constructor(
    private readonly extensionPath: string,
    private readonly channel: ChannelConfig = resolveChannelConfig(),
  ) {}

  createDebugAdapterDescriptor(): vscode.DebugAdapterDescriptor {
    return new vscode.DebugAdapterExecutable(adapterPath(this.extensionPath), this.channel.dapArgs);
  }
}

/** Fills in the project file location, resolves cached SVD, and checks launch prerequisites. */
export class ConfigurationProvider implements vscode.DebugConfigurationProvider {
  constructor(
    private readonly diagnostics: DiagnosticsManager,
    private readonly catalog: DeviceCatalog,
    private readonly svdCache: SvdCacheManager,
    private readonly peripherals: PeripheralsView,
    private readonly client: DataClient,
    private readonly getAdapterPath: () => string,
  ) {}

  provideDebugConfigurations(
    folder: vscode.WorkspaceFolder | undefined,
  ): vscode.ProviderResult<vscode.DebugConfiguration[]> {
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
      if (!configuration.workspaceFolder) {
        configuration.workspaceFolder = folder.uri.fsPath;
      }
      if (!configuration.project) {
        configuration.project = path.join(folder.uri.fsPath, ".haltd", "project.yaml");
      }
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
    const effectiveDevice =
      typeof configuration.device === "string" && configuration.device.trim()
        ? configuration.device.trim()
        : (yamlCfg?.device ?? undefined);
    const effectiveElf =
      typeof configuration.elf === "string" && configuration.elf.trim()
        ? configuration.elf.trim()
        : (yamlCfg?.elf ?? undefined);
    const effectiveSvd =
      typeof configuration.svd === "string" && configuration.svd.trim()
        ? configuration.svd.trim()
        : (yamlCfg?.svd ?? undefined);

    const preflightConfig: vscode.DebugConfiguration = {
      ...configuration,
      ...(effectiveDevice ? { device: effectiveDevice } : {}),
      ...(effectiveElf ? { elf: effectiveElf } : {}),
      ...(effectiveSvd ? { svd: effectiveSvd } : {}),
    };
    if (!this.diagnostics.preflightLaunch(preflightConfig)) {
      return undefined;
    }

    if (!effectiveSvd && effectiveDevice) {
      const localSvd = this.svdCache.findLocal(effectiveDevice);
      if (localSvd) {
        configuration.svd = localSvd;
        this.diagnostics.logInfo(`Using cached/local SVD for ${effectiveDevice}: ${localSvd}`);
      } else if (this.svdCache.autoDownloadEnabled()) {
        void this.svdCache.ensureForDevice(effectiveDevice).then(async (fetchedPath) => {
          if (!fetchedPath) {
            return;
          }
          const active = vscode.debug.activeDebugSession;
          if (active && active.type === DEBUG_TYPE) {
            try {
              await active.customRequest("haltd/reloadSvd", { path: fetchedPath });
              this.peripherals.refresh();
              this.diagnostics.logInfo(
                `Hot-loaded fetched SVD for ${effectiveDevice}: ${fetchedPath}`,
              );
            } catch {
              // Session may have ended before fetch completed; cached on disk for next run.
            }
          }
        });
      }
    }
    return configuration;
  }
}
