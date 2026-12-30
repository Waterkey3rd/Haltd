import * as fs from "fs";
import * as os from "os";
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
  readLogTail,
  sanitizeValue,
  wsCloseExplanation,
} from "./errorsCore";

const MAX_RECENT_LOGS = 200;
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

function sanitizeConfig(config: Record<string, unknown>): Record<string, unknown> {
  const roots = (vscode.workspace.workspaceFolders ?? []).map((f) => f.uri.fsPath);
  return sanitizeValue(config, roots) as Record<string, unknown>;
}

/** Thin diagnostic presenter forwarding structured `HaltdDiagnostic` from daemon RPC/DAP. */
export class DiagnosticsManager implements vscode.Disposable {
  readonly outputChannel: vscode.LogOutputChannel;
  private readonly recentLogs: string[] = [];
  private lastDiagnostic?: { at: string; context: string; diagnostic: HaltdDiagnostic };
  private lastLaunchConfig?: Record<string, unknown>;
  private lastWsClose?: WsCloseInfo & { at: string };
  private overrideServeLogPath?: string;

  constructor(
    private readonly context: vscode.ExtensionContext,
    private readonly getAdapterPath: () => string,
    private readonly client: DataClient,
    private readonly channel: ChannelConfig = resolveChannelConfig(),
  ) {
    this.outputChannel = vscode.window.createOutputChannel("Haltd", { log: true });
  }

  setServeLogPath(logPath: string | null | undefined): void {
    this.overrideServeLogPath = logPath?.trim() || undefined;
  }

  private resolveServeLogPath(): string | undefined {
    return this.overrideServeLogPath && fs.existsSync(this.overrideServeLogPath)
      ? this.overrideServeLogPath
      : findServeLogPath();
  }

  private pushLog(level: "INFO" | "WARN" | "ERROR" | "DEBUG", message: string): void {
    const ts = new Date().toISOString();
    for (const line of message.split(/\r?\n/)) {
      this.recentLogs.push(`${ts} [${level}] ${line}`);
      if (this.recentLogs.length > MAX_RECENT_LOGS) this.recentLogs.shift();
    }
    this.outputChannel[level.toLowerCase() as "info" | "warn" | "error" | "debug"](message);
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

  private extractDiagnostic(error: unknown, context: string): HaltdDiagnostic {
    if (error instanceof HaltdClientError) return error.diagnostic;
    if (error instanceof BackendRpcError && error.haltd && isHaltdDiagnostic(error.haltd)) {
      return error.haltd;
    }
    if (isHaltdDiagnostic(error)) return error;
    return {
      id: 2099,
      code: "E_INTERNAL",
      message: error instanceof Error ? error.message : String(error),
      detail: `context=${context}`,
      causes: [],
      actions: [vscode.l10n.t('Open the Haltd output channel or run "Haltd: Collect Diagnostics"')],
    };
  }

  private formatDiagnosticDetails(diag: HaltdDiagnostic, context: string): string {
    return [
      `[${diag.code}] (${context}) ${diag.message}`,
      ...(diag.detail ? [`  detail: ${diag.detail}`] : []),
      ...(diag.causes.length
        ? [`  ${vscode.l10n.t("Possible causes:")}`, ...diag.causes.map((c) => `    - ${c}`)]
        : []),
      ...(diag.actions.length
        ? [`  ${vscode.l10n.t("Suggested actions:")}`, ...diag.actions.map((a) => `    - ${a}`)]
        : []),
    ].join("\n");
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
        const doc = await vscode.workspace.openTextDocument(vscode.Uri.file(serveLog));
        await vscode.window.showTextDocument(doc, { preview: true });
      }
    } else if (choice === btnCopy) {
      await vscode.env.clipboard.writeText(await this.collectDiagnosticsMarkdown());
      void vscode.window.showInformationMessage(
        vscode.l10n.t("Haltd: Diagnostics copied to clipboard"),
      );
    }
  }

  async reportError(error: unknown, context = "Command"): Promise<void> {
    const diag = this.extractDiagnostic(error, context);
    this.lastDiagnostic = { at: new Date().toISOString(), context, diagnostic: diag };
    this.logError(this.formatDiagnosticDetails(diag, context));
    await this.showDiagnosticToast(diag);
  }

  recordWsClose(info: WsCloseInfo): void {
    this.lastWsClose = { ...info, at: new Date().toISOString() };
    if (info.expected) return;
    const { cause, action } = wsCloseExplanation(info, this.channel.httpPort);
    this.logWarn(`WebSocket closed: ${cause}. ${action}`);
  }

  recordFault(fault: unknown): void {
    this.logError(`Target fault captured:\n${JSON.stringify(fault, null, 2)}`);
  }

  preflightLaunch(config: vscode.DebugConfiguration): boolean {
    if (typeof config.device !== "string" || !config.device.trim()) {
      void this.reportError(
        new HaltdClientError({
          id: 1011,
          code: "E_CONFIG",
          message: vscode.l10n.t(
            'Missing target "device" in configuration (.haltd/project.yaml or launch.json)',
          ),
          causes: [],
          actions: [vscode.l10n.t('Run "Haltd: Configure Project" or "Haltd: Select Device"')],
        }),
        "Launch Preflight",
      );
      return false;
    }
    const elf = typeof config.elf === "string" ? config.elf.trim() : "";
    if (!elf || (!fs.existsSync(elf) && !config.preLaunchTask)) {
      void this.reportError(
        new HaltdClientError({
          id: 1004,
          code: "E_ELF",
          message: elf
            ? vscode.l10n.t("ELF file not found: {0}", elf)
            : vscode.l10n.t(
                'Missing firmware "elf" path in configuration (.haltd/project.yaml or launch.json)',
              ),
          causes: [],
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
    this.lastLaunchConfig = sanitizeConfig(config);
    return true;
  }

  createTrackerFactory(): vscode.DebugAdapterTrackerFactory {
    return {
      createDebugAdapterTracker: (session) => {
        this.logInfo(
          `Debug session "${session.name}" (${session.configuration.request ?? "launch"})`,
        );
        let shuttingDown = false;
        let exitedCleanly = false;
        return {
          onWillReceiveMessage: (raw: unknown) => {
            const msg = raw as {
              type?: string;
              command?: string;
              arguments?: Record<string, unknown>;
            };
            if (msg?.type !== "request" || !msg.command) return;
            if (msg.command === "terminate" || msg.command === "disconnect") shuttingDown = true;
            if ((msg.command === "launch" || msg.command === "attach") && msg.arguments) {
              this.lastLaunchConfig = sanitizeConfig(msg.arguments);
            }
            if (!NOISY_DAP_COMMANDS.has(msg.command))
              this.pushLog("DEBUG", `DAP -> ${msg.command}`);
          },
          onDidSendMessage: (raw: unknown) => {
            const msg = raw as {
              type?: string;
              event?: string;
              command?: string;
              success?: boolean;
              message?: string;
              body?: { haltd?: unknown };
            };
            if (msg?.type === "event" && msg.event === "terminated") shuttingDown = true;
            if (msg?.type === "response" && msg.success === false) {
              const command = msg.command ?? "unknown";
              const diag = isHaltdDiagnostic(msg.body?.haltd)
                ? msg.body.haltd
                : this.extractDiagnostic(msg.message ?? "DAP request failed", `DAP ${command}`);
              this.lastDiagnostic = {
                at: new Date().toISOString(),
                context: `DAP ${command}`,
                diagnostic: diag,
              };
              this.logError(this.formatDiagnosticDetails(diag, `DAP ${command}`));
              if (command === "launch" || command === "attach" || command === "configurationDone") {
                void this.showDiagnosticToast(diag);
              }
            }
          },
          onError: (error: Error) => {
            if (!shuttingDown && !exitedCleanly) void this.reportError(error, "DebugAdapter");
          },
          onExit: (code: number | undefined, signal: string | undefined) => {
            if ((code === undefined || code === 0) && !signal) {
              exitedCleanly = true;
              return;
            }
            const diag = adapterExitDiagnostic(
              code,
              signal,
              this.getAdapterPath(),
              this.channel.httpPort,
              this.channel.dapPort,
            );
            this.lastDiagnostic = {
              at: new Date().toISOString(),
              context: "DebugAdapter Exit",
              diagnostic: diag,
            };
            this.logError(this.formatDiagnosticDetails(diag, "DebugAdapter Exit"));
            void this.showDiagnosticToast(diag);
          },
        };
      },
    };
  }

  async collectDiagnosticsMarkdown(): Promise<string> {
    let backendStatus: unknown = this.client.connected ? "connected" : "disconnected";
    if (this.client.connected) {
      backendStatus = await Promise.race([
        this.client.call("session.status").catch((e) => String(e)),
        new Promise<string>((r) => setTimeout(() => r("timeout"), 1000)),
      ]);
    }
    const serveLogPath = this.resolveServeLogPath();
    const serveTail = serveLogPath ? readLogTail(serveLogPath, SERVE_LOG_TAIL_LINES) : undefined;
    const block = (title: string, data: unknown, lang = "json") => [
      "",
      `## ${title}`,
      `\`\`\`${lang}`,
      typeof data === "string" ? data : JSON.stringify(data, null, 2),
      "```",
    ];
    return [
      "# Haltd Diagnostics Report",
      "",
      `- **Generated**: ${new Date().toISOString()}`,
      `- **Extension**: ${String(this.context.extension.packageJSON.version ?? "unknown")} · **VS Code**: ${vscode.version}`,
      `- **Platform**: ${process.platform} ${process.arch} (${os.release()})`,
      `- **Adapter**: \`${sanitizeValue(this.getAdapterPath(), []) as string}\``,
      ...block("Backend Session Status", backendStatus),
      ...(this.lastLaunchConfig ? block("Last Launch Config", this.lastLaunchConfig) : []),
      ...(this.lastDiagnostic ? block("Last Diagnostic", this.lastDiagnostic) : []),
      ...(this.lastWsClose ? block("Last WebSocket Close", this.lastWsClose) : []),
      ...(serveTail ? block(`serve.log (last ${SERVE_LOG_TAIL_LINES})`, serveTail, "text") : []),
      ...block(
        `Extension Log (${this.recentLogs.length})`,
        this.recentLogs.join("\n") || "<empty>",
        "text",
      ),
      "",
    ].join("\n");
  }

  async openDiagnosticsReport(): Promise<void> {
    const doc = await vscode.workspace.openTextDocument({
      language: "markdown",
      content: await this.collectDiagnosticsMarkdown(),
    });
    await vscode.window.showTextDocument(doc, { preview: false });
  }

  dispose(): void {
    this.outputChannel.dispose();
  }
}
