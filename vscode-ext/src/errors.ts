import { execFileSync } from "child_process";
import * as fs from "fs";
import * as os from "os";
import * as path from "path";
import * as vscode from "vscode";
import { type ChannelConfig, resolveChannelConfig } from "./channelConfig";
import {
  BackendRpcError,
  type DataClient,
  type HaltdDiagnostic,
  type WsCloseInfo,
} from "./dataClient";
import {
  adapterExitDiagnostic,
  findServeLogPath,
  isHaltdDiagnostic,
  parseSemverFromOutput,
  readLogTail,
  sanitizeValue,
  wsCloseExplanation,
} from "./errorsCore";

const MAX_RECENT_LOGS = 200;
const DAP_ERROR_TTL_MS = 3000;
const SERVE_LOG_TAIL_LINES = 50;
const NOISY_DAP_COMMANDS = new Set([
  "threads",
  "stackTrace",
  "scopes",
  "variables",
  "evaluate",
  "haltd/peripherals",
  "haltd/peripheralRead",
  "haltd/rtosTasks",
  "haltd/cycleCounter",
]);

export class HaltdClientError extends Error {
  constructor(readonly diagnostic: HaltdDiagnostic) {
    super(diagnostic.message);
    this.name = "HaltdClientError";
  }
}

interface RecordedDiagnostic {
  at: string;
  context: string;
  diagnostic: HaltdDiagnostic;
}

interface CachedVersion {
  adapter: string;
  mtimeMs: number;
  versionOutput: string;
}

function sanitizeConfig(config: Record<string, unknown>): Record<string, unknown> {
  const roots = (vscode.workspace.workspaceFolders ?? []).map((f) => f.uri.fsPath);
  return sanitizeValue(config, roots) as Record<string, unknown>;
}

export class DiagnosticsManager implements vscode.Disposable {
  readonly outputChannel: vscode.LogOutputChannel;
  private readonly recentLogs: string[] = [];
  private readonly recentDapErrors: Array<{
    command: string;
    at: number;
    diagnostic: HaltdDiagnostic;
  }> = [];
  private lastDiagnostic: RecordedDiagnostic | undefined;
  private lastLaunchConfig: Record<string, unknown> | undefined;
  private lastWsClose: (WsCloseInfo & { at: string }) | undefined;
  private versionCache: CachedVersion | undefined;
  private overrideServeLogPath: string | undefined;

  constructor(
    private readonly context: vscode.ExtensionContext,
    private readonly getAdapterPath: () => string,
    private readonly client: DataClient,
    private readonly channel: ChannelConfig = resolveChannelConfig(),
  ) {
    this.outputChannel = vscode.window.createOutputChannel("Haltd", { log: true });
  }

  setServeLogPath(logPath: string | null | undefined): void {
    const trimmed = logPath?.trim();
    this.overrideServeLogPath = trimmed ? trimmed : undefined;
  }

  private resolveServeLogPath(): string | undefined {
    if (this.overrideServeLogPath && fs.existsSync(this.overrideServeLogPath)) {
      return this.overrideServeLogPath;
    }
    return findServeLogPath(this.channel.channel);
  }

  private pushLog(level: "INFO" | "WARN" | "ERROR" | "DEBUG", message: string): void {
    const timestamp = new Date().toISOString();
    for (const line of message.split(/\r?\n/)) {
      this.recentLogs.push(`${timestamp} [${level}] ${line}`);
      if (this.recentLogs.length > MAX_RECENT_LOGS) {
        this.recentLogs.shift();
      }
    }
    switch (level) {
      case "INFO":
        this.outputChannel.info(message);
        break;
      case "WARN":
        this.outputChannel.warn(message);
        break;
      case "ERROR":
        this.outputChannel.error(message);
        break;
      case "DEBUG":
        this.outputChannel.debug(message);
        break;
    }
  }

  logInfo(message: string): void {
    this.pushLog("INFO", message);
  }

  logWarn(message: string): void {
    this.pushLog("WARN", message);
  }

  logError(message: string): void {
    this.pushLog("ERROR", message);
  }

  private recordDiagnostic(context: string, diagnostic: HaltdDiagnostic): void {
    this.lastDiagnostic = {
      at: new Date().toISOString(),
      context,
      diagnostic,
    };
  }

  private extractDiagnostic(error: unknown, context: string): HaltdDiagnostic {
    if (error instanceof HaltdClientError) {
      return error.diagnostic;
    }
    if (error instanceof BackendRpcError && error.haltd && isHaltdDiagnostic(error.haltd)) {
      return error.haltd;
    }
    if (isHaltdDiagnostic(error)) {
      return error;
    }

    const message = error instanceof Error ? error.message : String(error);
    const now = Date.now();
    while (this.recentDapErrors.length > 0 && now - this.recentDapErrors[0].at > DAP_ERROR_TTL_MS) {
      this.recentDapErrors.shift();
    }
    for (let i = this.recentDapErrors.length - 1; i >= 0; i--) {
      const entry = this.recentDapErrors[i];
      if (message === entry.diagnostic.message || message.includes(entry.diagnostic.message)) {
        return entry.diagnostic;
      }
    }

    const lower = message.toLowerCase();
    if (lower.includes("haltd backend is not connected") || lower.includes("connection lost")) {
      return {
        id: 2003,
        code: "E_WS_DISCONNECTED",
        message,
        detail: `context=${context}`,
        causes: [
          vscode.l10n.t(
            "Backend WebSocket is not connected yet or was lost (start a debug session first)",
          ),
          vscode.l10n.t(
            "Backend daemon exited or port {0} has a conflict",
            String(this.channel.httpPort),
          ),
        ],
        actions: [
          vscode.l10n.t(
            "Press F5 to start debugging, or inspect the Haltd output channel and serve.log",
          ),
        ],
      };
    }
    if (lower.includes("cannot use hss")) {
      return {
        id: 2004,
        code: "E_HSS_CAPACITY",
        message,
        detail: `context=${context}`,
        causes: [
          vscode.l10n.t(
            "Selected expression is not a global/static scalar, or probe HSS budget is full",
          ),
        ],
        actions: [
          vscode.l10n.t("Verify the expression addresses a global/static variable"),
          vscode.l10n.t("Add it in Timeline using auto mode to fall back to polled sampling"),
        ],
      };
    }
    if (lower.includes("build task") || lower.includes("build failed")) {
      return {
        id: 2005,
        code: "E_PRELAUNCH_BUILD",
        message,
        detail: `context=${context}`,
        causes: [
          vscode.l10n.t(
            "preLaunchTask in launch.json does not exist, or the build returned a non-zero exit code",
          ),
        ],
        actions: [
          vscode.l10n.t("Check .vscode/tasks.json task names and compiler terminal output"),
        ],
      };
    }
    if (lower.includes("device list is unavailable")) {
      return {
        id: 2006,
        code: "E_DEVICE_LIST",
        message,
        detail: `context=${context}`,
        causes: [
          vscode.l10n.t(
            "haltd could not load the J-Link device database and fallback catalog failed",
          ),
        ],
        actions: [vscode.l10n.t("Check J-Link Software installation and haltd.path")],
      };
    }
    return {
      id: 2099,
      code: "E_INTERNAL",
      message,
      detail: `context=${context}`,
      causes: [vscode.l10n.t("Uncategorized error occurred; check full logs for details")],
      actions: [vscode.l10n.t('Open the Haltd output channel or run "Haltd: Collect Diagnostics"')],
    };
  }

  private formatDiagnosticDetails(diag: HaltdDiagnostic, context: string): string {
    const lines = [`[${diag.code}] (${context}) ${diag.message}`];
    if (diag.detail) {
      lines.push(`  detail: ${diag.detail}`);
    }
    if (diag.causes.length > 0) {
      lines.push(`  ${vscode.l10n.t("Possible causes:")}`);
      for (const cause of diag.causes) {
        lines.push(`    - ${cause}`);
      }
    }
    if (diag.actions.length > 0) {
      lines.push(`  ${vscode.l10n.t("Suggested actions:")}`);
      for (const action of diag.actions) {
        lines.push(`    - ${action}`);
      }
    }
    return lines.join("\n");
  }

  private async showDiagnosticToast(diag: HaltdDiagnostic): Promise<void> {
    const firstCause = diag.causes[0] ? vscode.l10n.t(" (cause: {0})", diag.causes[0]) : "";
    const text = `Haltd [${diag.code}]: ${diag.message}${firstCause}`;
    const btnConfigure = vscode.l10n.t("Configure Project");
    const btnDetails = vscode.l10n.t("View Details");
    const btnLogs = vscode.l10n.t("Open Logs");
    const btnCopy = vscode.l10n.t("Copy Diagnostics");
    const buttons =
      diag.code === "E_CONFIG" || diag.code === "E_ELF"
        ? [btnConfigure, btnDetails, btnLogs]
        : [btnDetails, btnLogs, btnCopy];
    const choice = await vscode.window.showErrorMessage(text, ...buttons);
    if (choice === btnConfigure) {
      await vscode.commands.executeCommand("haltd.configureProject");
    } else if (choice === btnDetails) {
      this.outputChannel.show(true);
    } else if (choice === btnLogs) {
      this.outputChannel.show(true);
      const serveLog = this.resolveServeLogPath();
      if (serveLog) {
        try {
          const doc = await vscode.workspace.openTextDocument(vscode.Uri.file(serveLog));
          await vscode.window.showTextDocument(doc, { preview: true });
        } catch {
          this.logWarn(`Unable to open backend log: ${serveLog}`);
        }
      } else {
        this.logInfo("Backend serve.log not found yet (daemon has not written logs)");
      }
    } else if (choice === btnCopy) {
      const report = await this.collectDiagnosticsMarkdown();
      await vscode.env.clipboard.writeText(report);
      void vscode.window.showInformationMessage(
        vscode.l10n.t("Haltd: Diagnostics copied to clipboard"),
      );
    }
  }

  async reportError(error: unknown, context = "Command"): Promise<void> {
    const diag = this.extractDiagnostic(error, context);
    this.recordDiagnostic(context, diag);
    this.logError(this.formatDiagnosticDetails(diag, context));
    await this.showDiagnosticToast(diag);
  }

  recordWsClose(info: WsCloseInfo): void {
    this.lastWsClose = { ...info, at: new Date().toISOString() };
    if (info.expected) {
      this.logInfo(`WebSocket 数据通道已按预期关闭 (code=${info.code})`);
      return;
    }
    const { cause, action } = wsCloseExplanation(info, this.channel.httpPort, this.channel.channel);
    this.logWarn(`WebSocket 意外断开: ${cause}。建议：${action}`);
  }

  recordFault(fault: unknown): void {
    this.logError(`Target fault captured:\n${JSON.stringify(fault, null, 2)}`);
  }

  private checkAdapterVersion(adapter: string): string | undefined {
    try {
      let mtimeMs = 0;
      if (fs.existsSync(adapter)) {
        mtimeMs = fs.statSync(adapter).mtimeMs;
      }
      if (
        this.versionCache &&
        this.versionCache.adapter === adapter &&
        this.versionCache.mtimeMs === mtimeMs
      ) {
        return this.versionCache.versionOutput;
      }
      const versionOutput = execFileSync(adapter, ["--version"], {
        timeout: 2000,
        encoding: "utf8",
      }).trim();
      this.versionCache = { adapter, mtimeMs, versionOutput };
      return versionOutput;
    } catch {
      return undefined;
    }
  }

  /**
   * Preflight checks run after VS Code substitutes `${workspaceFolder}` etc.,
   * immediately before spawning the debug adapter.
   */
  preflightLaunch(config: vscode.DebugConfiguration): boolean {
    const adapter = this.getAdapterPath();
    const looksLikePath =
      path.isAbsolute(adapter) || adapter.includes(path.sep) || adapter.includes("/");
    if (looksLikePath) {
      if (!fs.existsSync(adapter)) {
        void this.reportError(
          new HaltdClientError({
            id: 2001,
            code: "E_ADAPTER_EXEC",
            message: vscode.l10n.t("haltd executable not found: {0}", adapter),
            detail: `haltd.path="${adapter}"`,
            causes: [
              vscode.l10n.t(
                'Bundled binary is missing or settings.json "haltd.path" points to a nonexistent path',
              ),
            ],
            actions: [vscode.l10n.t('Check "haltd.path" or run cargo install --path bins/haltd')],
          }),
          "Launch Preflight",
        );
        return false;
      }
      if (process.platform !== "win32") {
        try {
          fs.accessSync(adapter, fs.constants.X_OK);
        } catch {
          void this.reportError(
            new HaltdClientError({
              id: 2001,
              code: "E_ADAPTER_EXEC",
              message: vscode.l10n.t("haltd lacks execute permission: {0}", adapter),
              detail: `chmod +x ${adapter}`,
              causes: [vscode.l10n.t("File permission bits do not include execute (+x)")],
              actions: [vscode.l10n.t('Run chmod +x "{0}" in a terminal and retry', adapter)],
            }),
            "Launch Preflight",
          );
          return false;
        }
      }
    }

    const versionOut = this.checkAdapterVersion(adapter);
    if (!versionOut) {
      void this.reportError(
        new HaltdClientError({
          id: 2001,
          code: "E_ADAPTER_EXEC",
          message: vscode.l10n.t('Cannot execute "{0} --version"', adapter),
          detail: `adapter="${adapter}"`,
          causes: [
            vscode.l10n.t(
              "haltd was not found on PATH, inside the extension bundle, or in ~/.cargo/bin",
            ),
            vscode.l10n.t(
              "Or the binary is corrupted, wrong architecture, or missing shared libraries",
            ),
          ],
          actions: [vscode.l10n.t('Point "haltd.path" to a valid haltd executable')],
        }),
        "Launch Preflight",
      );
      return false;
    }

    const extVersion = String(this.context.extension.packageJSON.version ?? "");
    const binVersion = parseSemverFromOutput(versionOut);
    if (extVersion && binVersion && extVersion !== binVersion) {
      this.logWarn(
        `Version mismatch: VS Code extension is ${extVersion}, adapter ${adapter} is ${binVersion}`,
      );
    }

    if (typeof config.device !== "string" || config.device.trim() === "") {
      void this.reportError(
        new HaltdClientError({
          id: 1011,
          code: "E_CONFIG",
          message: vscode.l10n.t(
            'Missing target "device" in configuration (.haltd/project.yaml or launch.json)',
          ),
          causes: [vscode.l10n.t("target.device is not set in .haltd/project.yaml or launch.json")],
          actions: [vscode.l10n.t('Run "Haltd: Configure Project" or "Haltd: Select Device"')],
        }),
        "Launch Preflight",
      );
      return false;
    }

    const elf = typeof config.elf === "string" ? config.elf.trim() : "";
    if (!elf) {
      const hasProgram = typeof config.program === "string" && config.program.trim() !== "";
      void this.reportError(
        new HaltdClientError({
          id: 1004,
          code: "E_ELF",
          message: vscode.l10n.t(
            'Missing firmware "elf" path in configuration (.haltd/project.yaml or launch.json)',
          ),
          causes: hasProgram
            ? [
                vscode.l10n.t(
                  'Configuration uses "program", but Haltd reads target.elf in .haltd/project.yaml (or "elf")',
                ),
              ]
            : [vscode.l10n.t("target.elf is not set in .haltd/project.yaml or launch.json")],
          actions: [
            vscode.l10n.t(
              'Run "Haltd: Configure Project" or set target.elf in .haltd/project.yaml',
            ),
          ],
        }),
        "Launch Preflight",
      );
      return false;
    }

    if (!fs.existsSync(elf)) {
      if (config.preLaunchTask) {
        this.logWarn(
          `ELF (${elf}) missing before launch; waiting for preLaunchTask "${String(config.preLaunchTask)}"`,
        );
      } else {
        void this.reportError(
          new HaltdClientError({
            id: 1004,
            code: "E_ELF",
            message: vscode.l10n.t("ELF file not found: {0}", elf),
            detail: `elf="${elf}"`,
            causes: [
              vscode.l10n.t(
                "Firmware has not been built yet, or target.elf in .haltd/project.yaml is misspelled",
              ),
            ],
            actions: [
              vscode.l10n.t("Build the firmware first, or verify target.elf and preLaunchTask"),
            ],
          }),
          "Launch Preflight",
        );
        return false;
      }
    }

    this.lastLaunchConfig = sanitizeConfig(config);
    return true;
  }

  createTrackerFactory(): vscode.DebugAdapterTrackerFactory {
    return {
      createDebugAdapterTracker: (session) => {
        this.logInfo(
          `开始调试会话 "${session.name}" (${session.configuration.request ?? "launch"})`,
        );
        let shuttingDown = false;
        let exitedCleanly = false;
        return {
          onWillReceiveMessage: (message: unknown) => {
            if (!message || typeof message !== "object") {
              return;
            }
            const msg = message as {
              type?: string;
              command?: string;
              arguments?: Record<string, unknown>;
            };
            if (msg.type === "request" && msg.command) {
              if (msg.command === "terminate" || msg.command === "disconnect") {
                shuttingDown = true;
              }
              if ((msg.command === "launch" || msg.command === "attach") && msg.arguments) {
                this.lastLaunchConfig = sanitizeConfig(msg.arguments);
              }
              if (!NOISY_DAP_COMMANDS.has(msg.command)) {
                this.pushLog("DEBUG", `DAP -> ${msg.command}`);
              }
            }
          },
          onDidSendMessage: (message: unknown) => {
            if (!message || typeof message !== "object") {
              return;
            }
            const msg = message as {
              type?: string;
              event?: string;
              command?: string;
              success?: boolean;
              message?: string;
              body?: { haltd?: unknown };
            };
            if (msg.type === "event" && msg.event === "terminated") {
              shuttingDown = true;
            }
            if (msg.type === "response" && msg.success === false) {
              const command = msg.command ?? "unknown";
              const diag = isHaltdDiagnostic(msg.body?.haltd)
                ? msg.body.haltd
                : this.extractDiagnostic(msg.message ?? "DAP request failed", `DAP ${command}`);
              this.recentDapErrors.push({ command, at: Date.now(), diagnostic: diag });
              if (this.recentDapErrors.length > 32) {
                this.recentDapErrors.shift();
              }
              this.recordDiagnostic(`DAP ${command}`, diag);
              this.logError(this.formatDiagnosticDetails(diag, `DAP ${command}`));
              if (command === "launch" || command === "attach" || command === "configurationDone") {
                void this.showDiagnosticToast(diag);
              }
            }
          },
          onError: (error: Error) => {
            if (shuttingDown || exitedCleanly) {
              this.pushLog("DEBUG", `Debug adapter pipe closed during shutdown: ${error.message}`);
              return;
            }
            this.logError(`Debug adapter transport error: ${error.message}`);
            void this.reportError(error, "DebugAdapter");
          },
          onExit: (code: number | undefined, signal: string | undefined) => {
            this.logInfo(
              `Debug adapter exited (code=${code ?? "null"}, signal=${signal ?? "none"})`,
            );
            if ((code === undefined || code === 0) && !signal) {
              exitedCleanly = true;
            }
            if ((code !== undefined && code !== 0) || signal) {
              const diag = adapterExitDiagnostic(
                code,
                signal,
                this.getAdapterPath(),
                this.channel.httpPort,
                this.channel.dapPort,
              );
              this.recordDiagnostic("DebugAdapter Exit", diag);
              this.logError(this.formatDiagnosticDetails(diag, "DebugAdapter Exit"));
              void this.showDiagnosticToast(diag);
            }
          },
        };
      },
    };
  }

  async collectDiagnosticsMarkdown(): Promise<string> {
    const extVersion = String(this.context.extension.packageJSON.version ?? "unknown");
    const adapter = this.getAdapterPath();
    const adapterVersion = this.checkAdapterVersion(adapter) ?? "<unavailable>";

    let backendStatus: unknown = this.client.connected
      ? "connected (status unavailable)"
      : "disconnected";
    if (this.client.connected) {
      try {
        backendStatus = await Promise.race([
          this.client.call("session.status"),
          new Promise<string>((resolve) => setTimeout(() => resolve("timeout"), 1000)),
        ]);
      } catch (err) {
        backendStatus = `error: ${err instanceof Error ? err.message : String(err)}`;
      }
    }

    const serveLogPath = this.resolveServeLogPath();
    const serveLogTail = serveLogPath ? readLogTail(serveLogPath, SERVE_LOG_TAIL_LINES) : undefined;

    const sections: string[] = [
      "# Haltd Diagnostics Report",
      "",
      `- **Generated**: ${new Date().toISOString()}`,
      `- **Extension Version**: ${extVersion}`,
      `- **VS Code Version**: ${vscode.version}`,
      `- **Platform**: ${process.platform} ${process.arch} (${os.release()})`,
      `- **Adapter Path**: \`${sanitizeValue(adapter, []) as string}\``,
      `- **Adapter --version**: \`${adapterVersion}\``,
      `- **WebSocket Status**: \`${this.client.connected ? "connected" : "disconnected"}\``,
      "",
      "## Backend Session Status",
      "```json",
      JSON.stringify(backendStatus, null, 2),
      "```",
    ];

    if (this.lastLaunchConfig) {
      sections.push(
        "",
        "## Last Launch Configuration (Sanitized)",
        "```json",
        JSON.stringify(this.lastLaunchConfig, null, 2),
        "```",
      );
    }

    if (this.lastDiagnostic) {
      sections.push(
        "",
        "## Last Structured Diagnostic",
        `- **Time**: ${this.lastDiagnostic.at}`,
        `- **Context**: ${this.lastDiagnostic.context}`,
        "```json",
        JSON.stringify(this.lastDiagnostic.diagnostic, null, 2),
        "```",
      );
    }

    if (this.lastWsClose) {
      sections.push(
        "",
        "## Last WebSocket Close",
        "```json",
        JSON.stringify(this.lastWsClose, null, 2),
        "```",
      );
    }

    if (serveLogPath) {
      sections.push(
        "",
        `## Backend serve.log (Last ${SERVE_LOG_TAIL_LINES} Lines)`,
        `Path: \`${sanitizeValue(serveLogPath, []) as string}\``,
        "```text",
        serveLogTail ?? "<unreadable>",
        "```",
      );
    }

    sections.push(
      "",
      `## Extension Log Buffer (Last ${this.recentLogs.length} Lines)`,
      "```text",
      this.recentLogs.length > 0 ? this.recentLogs.join("\n") : "<empty>",
      "```",
      "",
    );

    return sections.join("\n");
  }

  async openDiagnosticsReport(): Promise<void> {
    const content = await this.collectDiagnosticsMarkdown();
    const doc = await vscode.workspace.openTextDocument({
      language: "markdown",
      content,
    });
    await vscode.window.showTextDocument(doc, { preview: false });
  }

  dispose(): void {
    this.outputChannel.dispose();
  }
}
