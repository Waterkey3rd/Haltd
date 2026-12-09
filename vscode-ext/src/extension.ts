import { execFile } from "child_process";
import * as fs from "fs";
import * as os from "os";
import * as path from "path";
import * as vscode from "vscode";
import { BACKEND_PORT, DataClient } from "./dataClient";
import {
  describeCycles,
  PeripheralsView,
  showFault,
  TasksView,
  type PeripheralNode,
} from "./debugViews";
import { DeviceCatalog, registerDeviceAssist } from "./deviceAssist";
import { DiagnosticsManager } from "./errors";
import { resolveEditorExpression, type ResolveReply } from "./exprExtract";
import { LiveWatchController } from "./liveWatch";
import { OfflineSymbolResolver } from "./offlineSymbols";
import { loadWorkspaceHaltdConfig, syncLegacyVscodeToHaltd } from "./projectConfigCore";
import { provideWizardConfigurations, runConfigureProject } from "./projectSetup";
import type {
  AppendSignalsReply,
  PathsInfo,
  RecordingItemDto,
  RecordingStateNotification,
  RemoveSignalReply,
  SessionDisconnectedNotification,
  TimelinePreset,
  TimelinePresetFile,
} from "./shared/protocol";
import { SvdCacheManager } from "./svdCache";

const DEBUG_TYPE = "haltd";
const STATUS_MS = 1000;
const RTT_TERMINAL_CHANNEL = 0;
const BUILT_IN_WATCH_VIEW = "workbench.debug.watchExpressionsView";
const BUILT_IN_ADD_TO_WATCH = ["debug.addToWatchExpressions", "editor.debug.action.selectionToWatch"];
const BACKEND_URL = `http://127.0.0.1:${BACKEND_PORT}/timeline`;
const RTT_URL = `http://127.0.0.1:${BACKEND_PORT}/rtt`;

/** The configured path, then the copy packaged with the extension, then
 *  ~/.cargo/bin, which VS Code started from a desktop launcher often lacks on PATH. */
export function adapterPath(extensionPath: string): string {
  const configured = vscode.workspace.getConfiguration("haltd").get<string>("path", "haltd");
  if (configured !== "haltd") {
    return configured;
  }
  const executable = process.platform === "win32" ? "haltd.exe" : "haltd";
  const candidates = [path.join(extensionPath, "bin", executable), path.join(os.homedir(), ".cargo", "bin", executable)];
  return candidates.find((candidate) => fs.existsSync(candidate)) ?? configured;
}

function isDebugSessionActive(): boolean {
  return vscode.debug.activeDebugSession?.type === DEBUG_TYPE;
}

function primaryWorkspaceRoot(): string | undefined {
  return vscode.workspace.workspaceFolders?.[0]?.uri.fsPath;
}

function runEnsureDaemon(extensionPath: string): Promise<void> {
  const exe = adapterPath(extensionPath);
  return new Promise<void>((resolve, reject) => {
    execFile(exe, ["serve", "--ensure"], { timeout: 6000 }, (err, _stdout, stderr) => {
      if (err) {
        reject(new Error(stderr.trim() || err.message || "failed to start haltd daemon"));
        return;
      }
      resolve();
    });
  });
}

/** `haltd dap` starts the background process itself when needed. */
class AdapterFactory implements vscode.DebugAdapterDescriptorFactory {
  constructor(private readonly extensionPath: string) {}

  createDebugAdapterDescriptor(): vscode.DebugAdapterDescriptor {
    return new vscode.DebugAdapterExecutable(adapterPath(this.extensionPath), ["dap"]);
  }
}

function describeSpeed(speed: unknown): string {
  if (typeof speed === "number") {
    return speed >= 1000 ? `${speed / 1000}MHz` : `${speed}kHz`;
  }
  return "4MHz";
}

interface Stats {
  hss: { records: number; lost: number };
}

class StatusBar implements vscode.Disposable {
  private readonly item = vscode.window.createStatusBarItem(vscode.StatusBarAlignment.Left, 50);
  private session: vscode.DebugSession | undefined;
  private lastRecords = 0;
  private busyText: string | undefined;
  private readonly timer: NodeJS.Timeout;

  constructor(private readonly client: DataClient) {
    this.item.command = "haltd.showStats";
    this.timer = setInterval(() => void this.refresh(), STATUS_MS);
  }

  connected(session: vscode.DebugSession): void {
    this.session = session;
    this.busyText = undefined;
    this.render("");
    this.item.show();
  }

  busy(text: string): void {
    this.busyText = text;
    this.item.text = `$(sync~spin) ${text}`;
    this.item.show();
  }

  hide(): void {
    this.session = undefined;
    this.item.hide();
  }

  private render(detail: string): void {
    if (this.session && !this.busyText) {
      const { device, speed } = this.session.configuration;
      this.item.text = `$(plug) J-Link ${device} ● ${describeSpeed(speed)}${detail}`;
    }
  }

  private async refresh(): Promise<void> {
    if (!this.session || !this.client.connected) {
      return;
    }
    try {
      const stats = await this.client.call<Stats>("session.stats");
      const rate = stats.hss.records - this.lastRecords;
      this.lastRecords = stats.hss.records;
      this.render(rate > 0 ? ` │ HSS ${(rate / 1000).toFixed(1)}kHz ${stats.hss.lost} drop` : "");
    } catch {
      // Reconnecting; the next tick tries again.
    }
  }

  dispose(): void {
    clearInterval(this.timer);
    this.item.dispose();
  }
}

/** Run the session's preLaunchTask, resolving true if it succeeded. */
async function runBuildTask(
  name: string | undefined,
  diagnostics: DiagnosticsManager,
): Promise<boolean> {
  if (!name) {
    return true;
  }
  const tasks = await vscode.tasks.fetchTasks();
  const task = tasks.find((candidate) => candidate.name === name);
  if (!task) {
    void diagnostics.reportError(
      new Error(`build task "${name}" was not found`),
      "Build & Reload",
    );
    return false;
  }
  const execution = await vscode.tasks.executeTask(task);
  return new Promise<boolean>((resolve) => {
    const listener = vscode.tasks.onDidEndTaskProcess((event) => {
      if (event.execution === execution) {
        listener.dispose();
        resolve(event.exitCode === 0);
      }
    });
  });
}

async function buildAndReload(
  status: StatusBar,
  diagnostics: DiagnosticsManager,
): Promise<void> {
  const session = vscode.debug.activeDebugSession;
  if (!session || session.type !== DEBUG_TYPE) {
    void vscode.window.showWarningMessage("Haltd: no active debug session");
    return;
  }
  status.busy("Building");
  if (!(await runBuildTask(session.configuration.preLaunchTask, diagnostics))) {
    status.connected(session);
    void diagnostics.reportError(
      new Error("build failed; the target was not changed"),
      "Build & Reload",
    );
    return;
  }
  status.busy("Reloading");
  try {
    await session.customRequest("haltd/reload", { elf: session.configuration.elf });
  } catch (error) {
    void diagnostics.reportError(error, "Build & Reload");
  } finally {
    status.connected(session);
  }
}

interface VariableContext {
  variable?: { evaluateName?: string; name?: string };
}

/** The expression a command applies to: a Variables entry, the editor's
 *  selection, an automatically expanded chain + namespace expression at the
 *  cursor, or else whatever the user types. */
async function chooseExpression(
  client: DataClient,
  context?: VariableContext,
  offlineResolve?: (candidates: string[]) => Promise<ResolveReply | undefined>,
): Promise<string | undefined> {
  const fromVariables = context?.variable?.evaluateName ?? context?.variable?.name;
  if (fromVariables) {
    return fromVariables;
  }
  const editor = vscode.window.activeTextEditor;
  if (editor) {
    const resolved = await resolveEditorExpression(editor, client, offlineResolve);
    if (resolved) {
      return resolved;
    }
  }
  return vscode.window.showInputBox({ prompt: "Expression, e.g. g_state.items[2].gain" });
}

interface AddedSeries {
  seriesId: number;
  name: string;
  actualMode: string;
  error: string | null;
}

/** Plot an expression at the HSS rate when debugging, or validate and queue it
 *  in the daemon preset store when offline. */
async function addToTimelineByHss(
  client: DataClient,
  expression: string,
  timeline: BackendPanel,
  offlineSymbols: OfflineSymbolResolver,
): Promise<void> {
  if (!client.connected || !isDebugSessionActive()) {
    await client.ensureConnected();
    const inspected = await offlineSymbols.inspect(expression, 2);
    if (inspected.node.derefRequiresTarget) {
      throw new Error(`${expression}: requires a live target to dereference pointers`);
    }
    let exprs = inspected.leaves.map((leaf) => leaf.expr);
    if (exprs.length === 0 && inspected.node.plottable) {
      exprs = [inspected.node.expr];
    }
    if (exprs.length === 0) {
      throw new Error(`${expression} has no plottable scalar fields to add to Timeline`);
    }
    const workspace = primaryWorkspaceRoot();
    const res = await client.call<AppendSignalsReply>("timeline.presets.appendSignals", {
      ...(workspace ? { workspace } : {}),
      exprs,
    });
    if (res.added.length === 0) {
      void vscode.window.showInformationMessage(
        `Haltd: ${expression} is already queued in Timeline preset '${res.presetName}'`,
      );
    } else {
      void vscode.window.showInformationMessage(
        `Haltd: Queued ${res.added.length} signal(s) in Timeline preset '${res.presetName}' — they will load automatically when debugging starts`,
      );
    }
    return;
  }

  const { series } = await client.call<{ series: AddedSeries[] }>("timeline.add", { expr: expression, mode: "hss" });
  // "off" means set up and waiting for the Timeline's rate to be chosen.
  const failed = series.filter(
    (item) =>
      item.actualMode !== "hss" &&
      item.actualMode !== "probe-timed" &&
      item.actualMode !== "off",
  );
  await Promise.all(failed.map((item) => client.call("timeline.remove", { seriesId: item.seriesId })));
  if (series.length > 0 && failed.length === series.length) {
    throw new Error(`${expression} cannot use HSS: ${failed[0].error ?? "no capacity left"}`);
  }
  if (failed.length > 0) {
    void vscode.window.showWarningMessage(
      `Haltd: ${failed.length} of ${series.length} values did not fit in HSS and were not added`,
    );
  }
  await timeline.show();
}

function selectActivePreset(file: TimelinePresetFile): TimelinePreset | undefined {
  if (file.activePreset) {
    const exact = file.presets.find((p) => p.name === file.activePreset);
    if (exact) {
      return exact;
    }
  }
  return file.presets[0];
}

async function openOfflineTimelinePicker(
  client: DataClient,
  offlineSymbols: OfflineSymbolResolver,
): Promise<void> {
  await client.ensureConnected();
  const workspace = primaryWorkspaceRoot();
  const wsParam = workspace ? { workspace } : {};
  const presetFile = await client.call<TimelinePresetFile>("timeline.presets.list", wsParam);
  const active = selectActivePreset(presetFile);
  const presetName = active?.name ?? presetFile.activePreset;
  const signals = active?.signals ?? [];

  interface OfflineTimelinePickItem extends vscode.QuickPickItem {
    action: "remove" | "add" | "debug";
    expr?: string;
  }
  const items: OfflineTimelinePickItem[] = signals.map((sig) => ({
    label: `$(pulse) ${sig.expr}`,
    description: sig.mode.toUpperCase(),
    detail: `Queued in preset '${presetName ?? "default"}' · Select to remove`,
    action: "remove",
    expr: sig.expr,
  }));
  items.push(
    {
      label: "$(add) Add signal expression to Timeline queue…",
      detail: "Inspect ELF symbol statically and queue for next debug session",
      action: "add",
    },
    {
      label: "$(debug-start) Start Debugging (Haltd)",
      detail: "Start debugging to stream live HSS waveforms",
      action: "debug",
    },
  );
  const picked = await vscode.window.showQuickPick(items, {
    placeHolder:
      signals.length > 0
        ? `Offline Timeline Queue (${presetName ?? "default"}: ${signals.length} signal(s))`
        : "Offline Timeline Queue (empty) — select an action",
  });
  if (!picked) {
    return;
  }
  if (picked.action === "remove" && picked.expr) {
    const res = await client.call<RemoveSignalReply>("timeline.presets.removeSignal", {
      ...wsParam,
      expr: picked.expr,
    });
    if (res.removed) {
      void vscode.window.showInformationMessage(
        `Haltd: Removed '${picked.expr}' from offline Timeline preset '${res.presetName ?? "default"}'`,
      );
    }
    return;
  }
  if (picked.action === "add") {
    const expr = await vscode.window.showInputBox({
      prompt: "Expression to queue in Timeline (HSS), e.g. g_state.speed",
    });
    if (!expr?.trim()) {
      return;
    }
    const inspected = await offlineSymbols.inspect(expr.trim(), 2);
    if (inspected.node.derefRequiresTarget) {
      throw new Error(`${expr}: requires a live target to dereference pointers`);
    }
    let exprs = inspected.leaves.map((leaf) => leaf.expr);
    if (exprs.length === 0 && inspected.node.plottable) {
      exprs = [inspected.node.expr];
    }
    if (exprs.length === 0) {
      throw new Error(`${expr} has no plottable scalar fields`);
    }
    const res = await client.call<AppendSignalsReply>("timeline.presets.appendSignals", {
      ...wsParam,
      exprs,
    });
    void vscode.window.showInformationMessage(
      `Haltd: Queued ${res.added.length} signal(s) in Timeline preset '${res.presetName}'`,
    );
    return;
  }
  if (picked.action === "debug") {
    await vscode.commands.executeCommand("workbench.action.debug.start");
  }
}

async function autoApplyActivePresetOnBind(
  client: DataClient,
  diagnostics: DiagnosticsManager,
): Promise<void> {
  const listReply = await client.call<{ series: unknown[] }>("timeline.list");
  if ((listReply.series ?? []).length > 0) {
    return;
  }
  const workspace = primaryWorkspaceRoot();
  const presetFile = await client.call<TimelinePresetFile>(
    "timeline.presets.list",
    workspace ? { workspace } : {},
  );
  const targetPreset = presetFile.activePreset
    ? presetFile.presets.find((p) => p.name === presetFile.activePreset)
    : undefined;
  if (!targetPreset || targetPreset.signals.length === 0) {
    return;
  }
  await client.call("timeline.applyBatch", {
    replace: true,
    ...(targetPreset.rateHz !== null ? { rateHz: targetPreset.rateHz } : {}),
    signals: targetPreset.signals.map((sig) => ({
      kind: sig.kind,
      expr: sig.expr,
      mode: sig.mode,
      group: sig.group,
      color: sig.color,
    })),
  });
  diagnostics.logInfo(
    `Auto-applied Timeline preset '${targetPreset.name}' (${targetPreset.signals.length} signal(s))`,
  );
}

/** While a Haltd session runs, the built-in Add to Watch commands feed Live
 *  Watch instead. A later command registration takes precedence over the
 *  built-in one, and disposing it restores the original for other debuggers. */
class WatchTakeover implements vscode.Disposable {
  private active: vscode.Disposable[] = [];

  constructor(private readonly add: (context?: VariableContext) => Promise<void>) {}

  start(): void {
    if (this.active.length === 0) {
      this.active = BUILT_IN_ADD_TO_WATCH.map((id) =>
        vscode.commands.registerCommand(id, (context?: VariableContext) => this.add(context)),
      );
    }
  }

  dispose(): void {
    this.active.forEach((item) => item.dispose());
    this.active = [];
  }
}

function replacesWatchView(): boolean {
  return vscode.workspace.getConfiguration("haltd").get<boolean>("replaceWatchView", true);
}

/** Hides the built-in Watch view. Only works while the Run and Debug view is
 *  open, so it is tried again when execution first stops. */
function hideBuiltInWatch(): void {
  if (replacesWatchView()) {
    vscode.commands.executeCommand(`${BUILT_IN_WATCH_VIEW}.removeView`).then(undefined, () => undefined);
  }
}

function themeKindName(kind: vscode.ColorThemeKind): string {
  switch (kind) {
    case vscode.ColorThemeKind.Light:
      return "light";
    case vscode.ColorThemeKind.HighContrast:
      return "hc-dark";
    case vscode.ColorThemeKind.HighContrastLight:
      return "hc-light";
    default:
      return "dark";
  }
}

interface SaveExportRequest {
  type: "haltd:save-export";
  requestId: number;
  kind: "csv" | "hlrec" | "png";
  defaultFilename: string;
  params?: Record<string, unknown>;
  dataUrl?: string;
}

/** A page served by the backend, shown inside the editor with native save-dialog bridge. */
class BackendPanel {
  private panel: vscode.WebviewPanel | undefined;
  private themeSub: vscode.Disposable | undefined;
  private lastSaveDir: string | undefined;

  constructor(
    private readonly title: string,
    private readonly url: string,
    private readonly client?: DataClient,
    private readonly onError?: (error: unknown, context: string) => void,
  ) {}

  private defaultSaveUri(filename: string): vscode.Uri {
    const baseDir = this.lastSaveDir ?? vscode.workspace.workspaceFolders?.[0]?.uri.fsPath ?? os.homedir();
    return vscode.Uri.file(path.join(baseDir, filename));
  }

  private async handleSaveExport(req: SaveExportRequest): Promise<void> {
    const reply = (ok: boolean, message?: string, savedPath?: string) => {
      void this.panel?.webview.postMessage({
        type: "haltd:save-export-result",
        requestId: req.requestId,
        ok,
        message,
        path: savedPath,
      });
    };

    const filters: Record<string, string[]> =
      req.kind === "csv"
        ? { "CSV Files": ["csv"] }
        : req.kind === "hlrec"
          ? { "Haltd Recording": ["hlrec"] }
          : { "PNG Image": ["png"] };

    try {
      const targetUri = await vscode.window.showSaveDialog({
        defaultUri: this.defaultSaveUri(req.defaultFilename),
        filters,
        saveLabel: `Save ${req.kind.toUpperCase()}`,
      });
      if (!targetUri) {
        reply(false, "cancelled");
        return;
      }
      this.lastSaveDir = path.dirname(targetUri.fsPath);

      let summary = `Saved ${path.basename(targetUri.fsPath)}`;
      if (req.kind === "png") {
        const encoded = req.dataUrl?.split(",")[1];
        if (!encoded) {
          throw new Error("missing PNG image data");
        }
        fs.writeFileSync(targetUri.fsPath, Buffer.from(encoded, "base64"));
      } else if (req.kind === "hlrec") {
        if (!this.client) {
          throw new Error("data client unavailable");
        }
        await this.client.call("record.saveHlrec", {
          ...(req.params ?? {}),
          path: targetUri.fsPath,
        });
      } else {
        if (!this.client) {
          throw new Error("data client unavailable");
        }
        const res = await this.client.call<{ path: string; rows: number }>("record.export", {
          format: "csv",
          ...(req.params ?? {}),
          path: targetUri.fsPath,
        });
        summary = `Exported ${res.rows} rows to ${path.basename(targetUri.fsPath)}`;
      }

      reply(true, summary, targetUri.fsPath);
      const actionButtons = req.kind === "csv" ? ["Open File", "Reveal in Folder"] : ["Reveal in Folder"];
      const choice = await vscode.window.showInformationMessage(`Haltd: ${summary}`, ...actionButtons);
      if (choice === "Open File") {
        const doc = await vscode.workspace.openTextDocument(targetUri);
        await vscode.window.showTextDocument(doc, { preview: false });
      } else if (choice === "Reveal in Folder") {
        await vscode.commands.executeCommand("revealFileInOS", targetUri);
      }
    } catch (error) {
      const msg = error instanceof Error ? error.message : String(error);
      reply(false, msg);
      this.onError?.(error, `Export ${req.kind.toUpperCase()}`);
    }
  }

  async show(query?: Record<string, string>): Promise<void> {
    if (this.panel) {
      this.panel.reveal();
      if (query?.open) {
        void this.panel.webview.postMessage({
          type: "haltd:open-recording",
          target: query.open,
          ...(query.workspace ? { workspace: query.workspace } : {}),
        });
      }
      return;
    }
    const external = await vscode.env.asExternalUri(vscode.Uri.parse(this.url));
    const origin = `${external.scheme}://${external.authority}`;
    const initialKind = themeKindName(vscode.window.activeColorTheme.kind);
    const baseHref = external.toString(true);
    const qs = new URLSearchParams({ theme: initialKind, ...(query ?? {}) });
    const iframeSrc = `${baseHref}${baseHref.includes("?") ? "&" : "?"}${qs.toString()}`;
    this.panel = vscode.window.createWebviewPanel(`haltd.${this.title}`, this.title, vscode.ViewColumn.Beside, {
      enableScripts: true,
      retainContextWhenHidden: true,
    });
    this.panel.webview.html = `<!doctype html>
<html>
  <head>
    <meta http-equiv="Content-Security-Policy" content="default-src 'none'; frame-src ${origin}; style-src 'unsafe-inline'; script-src 'unsafe-inline';" />
    <style>html, body, iframe { width: 100%; height: 100%; margin: 0; padding: 0; border: 0; overflow: hidden; background: var(--vscode-editor-background); }</style>
  </head>
  <body>
    <iframe id="frame" src="${iframeSrc}"></iframe>
    <script>
      (() => {
        const vscodeApi = acquireVsCodeApi();
        const frame = document.getElementById("frame");
        const VARS = [
          "--vscode-editor-background",
          "--vscode-editor-foreground",
          "--vscode-sideBar-background",
          "--vscode-sideBar-foreground",
          "--vscode-sideBarSectionHeader-background",
          "--vscode-panel-border",
          "--vscode-widget-border",
          "--vscode-input-background",
          "--vscode-input-foreground",
          "--vscode-input-border",
          "--vscode-button-background",
          "--vscode-button-foreground",
          "--vscode-button-hoverBackground",
          "--vscode-focusBorder",
          "--vscode-descriptionForeground",
          "--vscode-errorForeground",
          "--vscode-editorWarning-foreground",
          "--vscode-list-hoverBackground",
          "--vscode-badge-background",
          "--vscode-badge-foreground",
          "--vscode-font-family",
          "--vscode-editor-font-family"
        ];
        function detectKind(overrideKind) {
          if (overrideKind) return overrideKind;
          const cl = document.body.classList;
          if (cl.contains("vscode-high-contrast-light")) return "hc-light";
          if (cl.contains("vscode-high-contrast")) return "hc-dark";
          if (cl.contains("vscode-light")) return "light";
          return "dark";
        }
        function sendTheme(overrideKind) {
          if (!frame || !frame.contentWindow) return;
          const style = getComputedStyle(document.documentElement);
          const vars = {};
          for (const name of VARS) {
            const val = style.getPropertyValue(name).trim();
            if (val) vars[name] = val;
          }
          frame.contentWindow.postMessage({
            type: "haltd:vscode-theme",
            kind: detectKind(overrideKind),
            themeName: document.body.dataset.vscodeThemeName || "",
            vars
          }, "*");
        }
        frame.addEventListener("load", () => sendTheme());
        window.addEventListener("message", (event) => {
          if (!event.data || typeof event.data !== "object") return;
          if (event.data.type === "haltd:request-theme") {
            sendTheme();
          } else if (event.data.type === "haltd:host-theme") {
            sendTheme(event.data.kind);
          } else if (event.data.type === "haltd:save-export") {
            vscodeApi.postMessage(event.data);
          } else if (
            event.data.type === "haltd:save-export-result" ||
            event.data.type === "haltd:open-recording"
          ) {
            frame?.contentWindow?.postMessage(event.data, "*");
          }
        });
        const observer = new MutationObserver(() => sendTheme());
        observer.observe(document.documentElement, { attributes: true, attributeFilter: ["style", "class"] });
        observer.observe(document.body, {
          attributes: true,
          attributeFilter: ["class", "data-vscode-theme-kind", "data-vscode-theme-name"]
        });
      })();
    </script>
  </body>
</html>`;
    this.panel.webview.onDidReceiveMessage((msg: unknown) => {
      if (msg && typeof msg === "object" && (msg as SaveExportRequest).type === "haltd:save-export") {
        void this.handleSaveExport(msg as SaveExportRequest);
      }
    });
    this.themeSub = vscode.window.onDidChangeActiveColorTheme((theme) => {
      void this.panel?.webview.postMessage({
        type: "haltd:host-theme",
        kind: themeKindName(theme.kind),
      });
    });
    this.panel.onDidDispose(() => {
      this.themeSub?.dispose();
      this.themeSub = undefined;
      this.panel = undefined;
    });
  }
}

/** RTT channel 0 as an interactive terminal. */
class RttTerminal {
  private terminal: vscode.Terminal | undefined;
  private readonly output = new vscode.EventEmitter<string>();
  private open = false;

  constructor(
    private readonly client: DataClient,
    private readonly onError: (error: unknown, context: string) => void,
  ) {
    client.on("rtt", (channel: number, data: Buffer) => {
      if (channel === RTT_TERMINAL_CHANNEL && this.open) {
        this.output.fire(data.toString("utf8").replace(/\r?\n/g, "\r\n"));
      }
    });
    client.on("open", () => {
      if (this.open) {
        this.subscribe();
      }
    });
  }

  private subscribe(): void {
    this.client
      .call("rtt.subscribe", { ch: RTT_TERMINAL_CHANNEL })
      .catch((e) => this.onError(e, "RTT Subscribe"));
  }

  show(): void {
    if (this.terminal && this.terminal.exitStatus === undefined) {
      this.terminal.show();
      return;
    }
    const pty: vscode.Pseudoterminal = {
      onDidWrite: this.output.event,
      open: () => {
        this.open = true;
        if (this.client.connected) {
          this.subscribe();
        }
      },
      close: () => {
        this.open = false;
        if (this.client.connected) {
          this.client.call("rtt.unsubscribe", { ch: RTT_TERMINAL_CHANNEL }).catch(() => undefined);
        }
      },
      handleInput: (data) => {
        const text = data.replace(/\r/g, "\n");
        this.client
          .call("rtt.write", { ch: RTT_TERMINAL_CHANNEL, data: text })
          .catch((e) => this.onError(e, "RTT Write"));
      },
    };
    this.terminal = vscode.window.createTerminal({ name: "RTT", pty });
    this.terminal.show();
  }
}

/** Fills in the project file location, resolves cached SVD, and checks launch prerequisites. */
class ConfigurationProvider implements vscode.DebugConfigurationProvider {
  constructor(
    private readonly diagnostics: DiagnosticsManager,
    private readonly catalog: DeviceCatalog,
    private readonly svdCache: SvdCacheManager,
    private readonly peripherals: PeripheralsView,
  ) {}

  provideDebugConfigurations(
    folder: vscode.WorkspaceFolder | undefined,
  ): vscode.ProviderResult<vscode.DebugConfiguration[]> {
    return provideWizardConfigurations(
      folder,
      this.catalog,
      this.svdCache,
      (msg) => this.diagnostics.logInfo(msg),
    );
  }

  resolveDebugConfiguration(
    folder: vscode.WorkspaceFolder | undefined,
    configuration: vscode.DebugConfiguration,
  ): vscode.DebugConfiguration {
    if (folder) {
      try {
        syncLegacyVscodeToHaltd(folder.uri.fsPath);
      } catch (err) {
        this.diagnostics.logInfo(
          `Legacy launch.json sync skipped: ${err instanceof Error ? err.message : String(err)}`,
        );
      }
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

  resolveDebugConfigurationWithSubstitutedVariables(
    folder: vscode.WorkspaceFolder | undefined,
    configuration: vscode.DebugConfiguration,
  ): vscode.DebugConfiguration | undefined {
    const wsRoot =
      folder?.uri.fsPath ??
      (typeof configuration.workspaceFolder === "string" && configuration.workspaceFolder.trim()
        ? configuration.workspaceFolder.trim()
        : undefined);
    const yamlCfg = wsRoot ? loadWorkspaceHaltdConfig(wsRoot) : {};
    const effectiveDevice =
      typeof configuration.device === "string" && configuration.device.trim()
        ? configuration.device.trim()
        : yamlCfg.device;
    const effectiveElf =
      typeof configuration.elf === "string" && configuration.elf.trim()
        ? configuration.elf.trim()
        : yamlCfg.elf;
    const effectiveSvd =
      typeof configuration.svd === "string" && configuration.svd.trim()
        ? configuration.svd.trim()
        : yamlCfg.svd;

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
              this.diagnostics.logInfo(`Hot-loaded fetched SVD for ${effectiveDevice}: ${fetchedPath}`);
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

export function activate(context: vscode.ExtensionContext): void {
  const client = new DataClient(() => runEnsureDaemon(context.extensionPath));
  const diagnostics = new DiagnosticsManager(context, () => adapterPath(context.extensionPath), client);
  const report = (error: unknown, source = "Command"): void => {
    void diagnostics.reportError(error, source);
  };
  const catalog = new DeviceCatalog(context.extensionPath, () => adapterPath(context.extensionPath), client);
  const svdCache = new SvdCacheManager((msg) => diagnostics.logInfo(msg));

  registerDeviceAssist(
    context,
    () => adapterPath(context.extensionPath),
    report,
    catalog,
    (entry) => {
      if (svdCache.autoDownloadEnabled()) {
        void svdCache.ensureForDevice(entry.name, { manufacturer: entry.manufacturer });
      }
    },
  );
  const offlineSymbols = new OfflineSymbolResolver(() => adapterPath(context.extensionPath), client);
  const offlineResolve = (candidates: string[]) => offlineSymbols.resolve(candidates);
  const status = new StatusBar(client);
  const timeline = new BackendPanel("Timeline", BACKEND_URL, client, report);
  const rttPanel = new BackendPanel("RTT", RTT_URL, client, report);
  const liveWatch = new LiveWatchController(
    context.extensionUri,
    client,
    {
      onAddToTimeline: (expr) => addToTimelineByHss(client, expr, timeline, offlineSymbols),
      onError: report,
    },
    offlineSymbols,
  );
  const rttTerminal = new RttTerminal(client, report);
  const liveWatchButton = vscode.window.createStatusBarItem(vscode.StatusBarAlignment.Left, 50);
  liveWatchButton.text = "$(eye) Live Watch";
  liveWatchButton.tooltip = "Open the Haltd Live Watch panel";
  liveWatchButton.command = "haltd.openLiveWatch";
  const timelineButton = vscode.window.createStatusBarItem(vscode.StatusBarAlignment.Left, 49);
  timelineButton.text = "$(graph-line) Timeline";
  timelineButton.tooltip = "Open the Haltd Timeline";
  timelineButton.command = "haltd.openTimeline";
  const rttButton = vscode.window.createStatusBarItem(vscode.StatusBarAlignment.Left, 48);
  rttButton.text = "$(terminal) RTT";
  rttButton.tooltip = "Open the RTT terminal";
  rttButton.command = "haltd.openRttTerminal";
  const peripherals = new PeripheralsView();
  const tasks = new TasksView();
  const cyclesItem = vscode.window.createStatusBarItem(vscode.StatusBarAlignment.Left, 47);
  cyclesItem.tooltip = "Cycles the core ran between the last two stops";
  let recordingState: RecordingStateNotification = {
    active: false,
    path: null,
    startedNs: null,
    samples: 0,
    dropped: 0,
    lastRecordingPath: null,
  };
  let hidePending = false;
  let boundSeen = false;
  let presetAutoApplied = false;

  const maybeAutoApplyPreset = () => {
    if (!boundSeen || presetAutoApplied || !client.connected || !isDebugSessionActive()) {
      return;
    }
    presetAutoApplied = true;
    void autoApplyActivePresetOnBind(client, diagnostics).catch((e) =>
      report(e, "Load Active Timeline Preset"),
    );
  };

  for (const folder of vscode.workspace.workspaceFolders ?? []) {
    try {
      const syncRes = syncLegacyVscodeToHaltd(folder.uri.fsPath);
      if (syncRes.synced) {
        diagnostics.logInfo(
          `Synced legacy .vscode config into .haltd for ${folder.name}: ${syncRes.addedFields.join(", ")}`,
        );
        if (syncRes.createdProjectYaml) {
          void vscode.window.showInformationMessage(
            `Haltd: 已将 ${folder.name} 的 .vscode/launch.json 配置自动同步至 .haltd/project.yaml（官方数据目录）`,
          );
        }
      }
    } catch (err) {
      diagnostics.logInfo(
        `Legacy .vscode sync skipped for ${folder.name}: ${err instanceof Error ? err.message : String(err)}`,
      );
    }
  }

  let elfWatchTimer: NodeJS.Timeout | undefined;
  const elfWatcher = vscode.workspace.createFileSystemWatcher("**/*.{elf,axf}");
  const projectYamlWatcher = vscode.workspace.createFileSystemWatcher("**/.haltd/{project,local}.yaml");
  const launchWatcher = vscode.workspace.createFileSystemWatcher("**/.vscode/launch.json");
  const scheduleOfflineElfRefresh = () => {
    if (elfWatchTimer) {
      clearTimeout(elfWatchTimer);
    }
    elfWatchTimer = setTimeout(() => {
      elfWatchTimer = undefined;
      offlineSymbols.invalidateCache();
      if (!isDebugSessionActive()) {
        void liveWatch.refreshOfflineNodes(true);
      }
    }, 500);
  };
  const syncLaunchUriToHaltd = (uri: vscode.Uri) => {
    const folder = vscode.workspace.getWorkspaceFolder(uri);
    if (folder) {
      try {
        const res = syncLegacyVscodeToHaltd(folder.uri.fsPath);
        if (res.synced) {
          diagnostics.logInfo(`Synced launch.json changes to .haltd: ${res.addedFields.join(", ")}`);
        }
      } catch {
        // Ignore transient invalid JSONC while user is editing launch.json
      }
    }
    scheduleOfflineElfRefresh();
  };
  elfWatcher.onDidChange(scheduleOfflineElfRefresh);
  elfWatcher.onDidCreate(scheduleOfflineElfRefresh);
  elfWatcher.onDidDelete(scheduleOfflineElfRefresh);
  projectYamlWatcher.onDidChange(scheduleOfflineElfRefresh);
  projectYamlWatcher.onDidCreate(scheduleOfflineElfRefresh);
  projectYamlWatcher.onDidDelete(scheduleOfflineElfRefresh);
  launchWatcher.onDidChange(syncLaunchUriToHaltd);
  launchWatcher.onDidCreate(syncLaunchUriToHaltd);
  launchWatcher.onDidDelete(scheduleOfflineElfRefresh);

  const addFromDebugger = async (item?: VariableContext) => {
    const expression = await chooseExpression(client, item, offlineResolve);
    if (expression) {
      if (isDebugSessionActive()) {
        client.start();
      }
      await liveWatch.add(expression, true);
    }
  };
  const takeover = new WatchTakeover((item) => addFromDebugger(item).catch((e) => report(e, "Add to Watch")));

  const syncWatches = () => {
    if (client.connected && isDebugSessionActive()) {
      liveWatch.sync().catch((e) => report(e, "Live Watch Sync"));
    }
  };
  client.on("recordState", (nextState: RecordingStateNotification) => {
    recordingState = nextState;
  });
  client.on("disconnected", (note: SessionDisconnectedNotification) => {
    diagnostics.logInfo(`Probe disconnected: ${note.reason}`);
    const extra = note.rolling
      ? ` (${note.rolling.segments} segment(s), ${note.rolling.spanSecs.toFixed(1)}s preserved)`
      : note.savedPath
        ? ` (saved to ${path.basename(note.savedPath)})`
        : "";
    void vscode.window
      .showWarningMessage(
        `Haltd: Probe disconnected${extra}. Waveforms remain available in Timeline.`,
        "Open Timeline",
      )
      .then((choice) => {
        if (choice === "Open Timeline") {
          void vscode.commands.executeCommand("haltd.openTimeline");
        }
      });
  });
  client.on("open", () => {
    diagnostics.logInfo("WebSocket 数据通道已连接");
    void client
      .call<PathsInfo>("paths.info")
      .then((info) => {
        svdCache.setCacheRoot(info.cacheRoot);
        diagnostics.setServeLogPath(info.serveLog);
      })
      .catch(() => undefined);
    void client
      .call<RecordingStateNotification>("record.status")
      .then((state) => {
        recordingState = state;
      })
      .catch(() => undefined);
    syncWatches();
    maybeAutoApplyPreset();
  });
  client.on("close", (info) => {
    diagnostics.recordWsClose(info);
    liveWatch.setRunState("disconnected");
  });

  const runStateTracker: vscode.DebugAdapterTrackerFactory = {
    createDebugAdapterTracker: (session) => ({
      onWillReceiveMessage: (message: unknown) => {
        const msg = message as { type?: string; command?: string };
        if (
          msg?.type === "request" &&
          (msg.command === "continue" ||
            msg.command === "next" ||
            msg.command === "stepIn" ||
            msg.command === "stepOut")
        ) {
          liveWatch.setRunState("running");
        }
      },
      onDidSendMessage: (message: unknown) => {
        const msg = message as {
          type?: string;
          event?: string;
          command?: string;
          success?: boolean;
          body?: { stackFrames?: unknown };
        };
        if (msg?.type === "event") {
          if (msg.event === "stopped") {
            liveWatch.setRunState("halted");
            liveWatch.onTargetStopped(session);
          } else if (msg.event === "continued") {
            liveWatch.setRunState("running");
          }
        } else if (msg?.type === "response") {
          if (msg.command === "stackTrace" && msg.success !== false) {
            liveWatch.recordStackFrames(msg.body?.stackFrames);
          } else if (msg.command === "configurationDone" && msg.success !== false) {
            setTimeout(() => liveWatch.revealOnDebugStart(), 120);
          }
        }
      },
    }),
  };

  context.subscriptions.push(
    diagnostics,
    status,
    liveWatch,
    liveWatchButton,
    timelineButton,
    rttButton,
    takeover,
    cyclesItem,
    elfWatcher,
    projectYamlWatcher,
    launchWatcher,
    {
      dispose: () => {
        if (elfWatchTimer) {
          clearTimeout(elfWatchTimer);
          elfWatchTimer = undefined;
        }
        client.stop();
      },
    },
    vscode.window.registerWebviewViewProvider("haltd.liveWatch", liveWatch, {
      webviewOptions: { retainContextWhenHidden: true },
    }),
    vscode.window.registerTreeDataProvider("haltd.peripherals", peripherals),
    vscode.window.registerTreeDataProvider("haltd.tasks", tasks),
    vscode.debug.onDidChangeActiveStackItem((stackItem) => {
      if (hidePending && stackItem) {
        hidePending = false;
        hideBuiltInWatch();
      }
      if (stackItem && vscode.debug.activeDebugSession?.type === DEBUG_TYPE) {
        peripherals.refresh();
        tasks.refresh();
        void liveWatch.refreshLocals(vscode.debug.activeDebugSession, stackItem);
      }
    }),
    vscode.debug.registerDebugConfigurationProvider(
      DEBUG_TYPE,
      new ConfigurationProvider(diagnostics, catalog, svdCache, peripherals),
    ),
    vscode.debug.registerDebugAdapterTrackerFactory(DEBUG_TYPE, diagnostics.createTrackerFactory()),
    vscode.debug.registerDebugAdapterTrackerFactory(DEBUG_TYPE, runStateTracker),
    vscode.debug.registerDebugAdapterDescriptorFactory(DEBUG_TYPE, new AdapterFactory(context.extensionPath)),
    vscode.debug.onDidStartDebugSession((session) => {
      if (session.type === DEBUG_TYPE) {
        boundSeen = false;
        presetAutoApplied = false;
        status.connected(session);
        liveWatchButton.show();
        timelineButton.show();
        rttButton.show();
        client.start();
        takeover.start();
        liveWatch.setRunState("running");
        hidePending = true;
        hideBuiltInWatch();
      }
    }),
    vscode.debug.onDidTerminateDebugSession((session) => {
      if (session.type === DEBUG_TYPE) {
        boundSeen = false;
        presetAutoApplied = false;
        status.hide();
        liveWatchButton.hide();
        timelineButton.hide();
        rttButton.hide();
        takeover.dispose();
        cyclesItem.hide();
        peripherals.clear();
        tasks.refresh();
        liveWatch.setRunState("disconnected");
      }
    }),
    vscode.debug.onDidReceiveDebugSessionCustomEvent((event) => {
      if (event.event === "haltd/bound" || event.event === "haltd/reloaded") {
        syncWatches();
        if (event.event === "haltd/bound") {
          boundSeen = true;
          liveWatch.revealOnDebugStart();
          maybeAutoApplyPreset();
        }
      } else if (event.event === "haltd/fault") {
        void showFault(event.body, diagnostics);
      } else if (event.event === "haltd/cycles") {
        cyclesItem.text = describeCycles(event.body);
        cyclesItem.show();
      }
    }),
    vscode.commands.registerCommand("haltd.buildAndReload", () => buildAndReload(status, diagnostics)),
    vscode.commands.registerCommand("haltd.refreshPeripherals", () => peripherals.refresh()),
    vscode.commands.registerCommand("haltd.refreshTasks", () => tasks.refresh()),
    vscode.commands.registerCommand("haltd.readRegister", (node: PeripheralNode) => {
      if (node.kind === "register") {
        peripherals.readRegister(node).catch((e) => report(e, "Read Peripheral Register"));
      }
    }),
    vscode.commands.registerCommand("haltd.writePeripheral", (node: PeripheralNode) => {
      if (node.kind !== "peripheral") {
        peripherals.write(node).catch((e) => report(e, "Write Peripheral"));
      }
    }),
    vscode.commands.registerCommand("haltd.configureProject", () =>
      runConfigureProject(catalog, svdCache, (msg) => diagnostics.logInfo(msg)).catch((e) =>
        report(e, "Configure Project"),
      ),
    ),
    vscode.commands.registerCommand("haltd.fetchSvd", async () => {
      try {
        let device = vscode.debug.activeDebugSession?.configuration.device as string | undefined;
        if (!device) {
          const ordered = await catalog.list();
          const picked = await vscode.window.showQuickPick(
            ordered.map((d) => ({ label: d.name, description: d.core, entry: d })),
            { placeHolder: "Select MCU to fetch/refresh official CMSIS-SVD", matchOnDescription: true },
          );
          if (!picked) {
            return;
          }
          device = picked.entry.name;
        }
        const svdPath = await vscode.window.withProgress(
          {
            location: vscode.ProgressLocation.Notification,
            title: `Haltd: Fetching official CMSIS-SVD for ${device}...`,
          },
          () => svdCache.ensureForDevice(device!, { forceRefresh: true }),
        );
        if (!svdPath) {
          void vscode.window.showWarningMessage(
            `Haltd: could not fetch an official CMSIS-SVD file for ${device}`,
          );
          return;
        }
        const active = vscode.debug.activeDebugSession;
        if (active && active.type === DEBUG_TYPE) {
          await active.customRequest("haltd/reloadSvd", { path: svdPath });
          peripherals.refresh();
        }
        void vscode.window.showInformationMessage(`Haltd: cached SVD at ${svdPath}`);
      } catch (error) {
        report(error, "Fetch SVD");
      }
    }),
    vscode.commands.registerCommand("haltd.addToWatch", async (item?: VariableContext | vscode.Uri) => {
      const varItem = item as VariableContext | undefined;
      const fromVariables = varItem?.variable?.evaluateName ?? varItem?.variable?.name;
      if (fromVariables) {
        if (vscode.debug.activeDebugSession?.type === DEBUG_TYPE) {
          client.start();
        }
        await liveWatch.add(fromVariables, true).catch((e) => report(e, "Add to Watch"));
        return;
      }
      const editor = vscode.window.activeTextEditor;
      const fromEditorMenu =
        item instanceof vscode.Uri ||
        (Boolean(item) && vscode.debug.activeDebugSession?.type === DEBUG_TYPE);
      if (editor && fromEditorMenu) {
        const expr = await resolveEditorExpression(editor, client, offlineResolve);
        if (expr) {
          if (vscode.debug.activeDebugSession?.type === DEBUG_TYPE) {
            client.start();
          }
          await liveWatch.add(expr, true).catch((e) => report(e, "Add to Watch"));
          return;
        }
      }
      await liveWatch.focusInputOrReveal().catch((e) => report(e, "Add to Watch"));
    }),
    vscode.commands.registerCommand("haltd.addSelectionToWatch", () =>
      addFromDebugger().catch((e) => report(e, "Add Selection to Watch")),
    ),
    vscode.commands.registerCommand("haltd.openLiveWatch", () =>
      liveWatch.revealPanel(false).catch((e) => report(e, "Open Live Watch")),
    ),
    vscode.commands.registerCommand("haltd.popOutLiveWatch", () =>
      liveWatch.popOut().catch((e) => report(e, "Pop Out Live Watch")),
    ),
    vscode.commands.registerCommand("haltd.dockLiveWatchToPanel", () =>
      liveWatch.dockToPanel().catch((e) => report(e, "Dock Live Watch")),
    ),
    vscode.commands.registerCommand("haltd.configureWatchColumns", () =>
      liveWatch.configureColumnsPicker().catch((e) => report(e, "Configure Live Watch Columns")),
    ),
    vscode.commands.registerCommand("haltd.addToTimeline", async (item?: VariableContext) => {
      const expression = await chooseExpression(client, item, offlineResolve);
      if (expression) {
        await addToTimelineByHss(client, expression, timeline, offlineSymbols).catch((e) =>
          report(e, "Add to Timeline"),
        );
      }
    }),
    vscode.commands.registerCommand("haltd.addSelectionToTimeline", async () => {
      const expression = await chooseExpression(client, undefined, offlineResolve);
      if (expression) {
        await addToTimelineByHss(client, expression, timeline, offlineSymbols).catch((e) =>
          report(e, "Add Selection to Timeline"),
        );
      }
    }),
    vscode.commands.registerCommand("haltd.loadTimelinePreset", async () => {
      try {
        await client.ensureConnected();
        const workspace = primaryWorkspaceRoot();
        const wsParam = workspace ? { workspace } : {};
        const reply = await client.call<TimelinePresetFile>("timeline.presets.list", wsParam);
        const presets = reply.presets ?? [];
        if (presets.length === 0) {
          void vscode.window.showInformationMessage("Haltd: no saved Timeline presets in this workspace yet");
          return;
        }
        const picked = await vscode.window.showQuickPick(
          presets.map((p) => ({
            label: p.name,
            description: `${p.signals.length} signals${p.rateHz ? ` · ${p.rateHz} Hz` : ""}`,
            preset: p,
          })),
          { placeHolder: "Select Timeline preset to load" },
        );
        if (!picked) {
          return;
        }
        await client.call("timeline.applyBatch", {
          replace: true,
          ...(picked.preset.rateHz !== undefined && picked.preset.rateHz !== null
            ? { rateHz: picked.preset.rateHz }
            : {}),
          signals: picked.preset.signals,
        });
        await client.call("timeline.presets.setActive", { ...wsParam, name: picked.preset.name });
        await timeline.show();
      } catch (error) {
        report(error, "Load Timeline Preset");
      }
    }),
    vscode.commands.registerCommand("haltd.openTimeline", () =>
      (async () => {
        const workspace = primaryWorkspaceRoot();
        const baseQuery = workspace ? { workspace } : undefined;
        if (client.connected && isDebugSessionActive()) {
          await timeline.show(baseQuery);
          return;
        }
        await client.ensureConnected();
        const list = await client.call<{ series?: unknown[] }>("timeline.list").catch(() => ({ series: [] }));
        if ((list.series ?? []).length > 0) {
          await timeline.show(baseQuery);
          return;
        }
        const recReply = await client
          .call<{ recordings?: RecordingItemDto[] }>("record.list", workspace ? { workspace } : {})
          .catch(() => ({ recordings: [] }));
        const latest = recReply.recordings?.[0];
        if (latest) {
          await timeline.show({
            ...(workspace ? { workspace } : {}),
            open: latest.id,
          });
          return;
        }
        await openOfflineTimelinePicker(client, offlineSymbols);
      })().catch((e) => report(e, "Open Timeline")),
    ),
    vscode.commands.registerCommand("haltd.openRttTerminal", () => rttTerminal.show()),
    vscode.commands.registerCommand("haltd.openRttPanel", () => rttPanel.show().catch((e) => report(e, "Open RTT Panel"))),
    vscode.commands.registerCommand("haltd.openTimelineInBrowser", () =>
      vscode.env.openExternal(vscode.Uri.parse(BACKEND_URL)),
    ),
    vscode.commands.registerCommand("haltd.startRecording", async () => {
      try {
        await client.ensureConnected();
        const statusReply = await client.call<RecordingStateNotification>("record.status");
        recordingState = statusReply;
        if (recordingState.active) {
          const result = await client.call<{ path: string; samples: number }>("record.stop");
          recordingState = { ...recordingState, active: false, lastRecordingPath: result.path };
          const choice = await vscode.window.showInformationMessage(
            `Haltd: recorded ${result.samples} samples`,
            "Export CSV...",
            "Reveal in Folder",
          );
          if (choice === "Export CSV...") {
            const folder = vscode.workspace.workspaceFolders?.[0]?.uri.fsPath ?? os.homedir();
            const dest = await vscode.window.showSaveDialog({
              defaultUri: vscode.Uri.file(path.join(folder, `haltd-recording-${Date.now()}.csv`)),
              filters: { "CSV Files": ["csv"] },
            });
            if (dest) {
              const exported = await client.call<{ path: string; rows: number }>("record.export", {
                format: "csv",
                fromRecording: true,
                hlrecPath: result.path,
                zoh: true,
                relativeTime: true,
                path: dest.fsPath,
              });
              const openChoice = await vscode.window.showInformationMessage(
                `Haltd: exported ${exported.rows} rows to ${path.basename(dest.fsPath)}`,
                "Open File",
              );
              if (openChoice === "Open File") {
                const doc = await vscode.workspace.openTextDocument(dest);
                await vscode.window.showTextDocument(doc, { preview: false });
              }
            }
          } else if (choice === "Reveal in Folder") {
            await vscode.commands.executeCommand("revealFileInOS", vscode.Uri.file(result.path));
          }
        } else {
          const started = await client.call<{ path: string }>("record.start");
          recordingState = { ...recordingState, active: true, path: started.path };
          void vscode.window.showInformationMessage("Haltd: recording; run this command again to stop");
        }
      } catch (error) {
        report(error, "Recording");
      }
    }),
    vscode.commands.registerCommand("haltd.showStats", async () => {
      try {
        const stats = await client.call("session.stats", { includeCalls: true });
        diagnostics.logInfo(`Session stats:\n${JSON.stringify(stats, null, 2)}`);
        diagnostics.outputChannel.show(true);
      } catch (error) {
        report(error, "Show Statistics");
      }
    }),
    vscode.commands.registerCommand("haltd.collectDiagnostics", () =>
      diagnostics.openDiagnosticsReport().catch((e) => report(e, "Collect Diagnostics")),
    ),
  );
}

export function deactivate(): void {}
