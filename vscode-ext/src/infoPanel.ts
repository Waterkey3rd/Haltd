import { execFile } from "node:child_process";
import * as crypto from "node:crypto";
import * as fs from "node:fs";
import * as path from "node:path";
import { promisify } from "node:util";
import * as vscode from "vscode";
import type { DataClient } from "./dataClient";
import type { DiagnosticsManager } from "./errors";
import { buildBaselineFromMap } from "./infoPanelCore";
import { fetchProbeInventory } from "./probePicker";
import { type ProbeRow, planProbeEdit, type Selection } from "./probePickerCore";
import {
  ensureHaltdGitignore,
  type HaltdLocalPatch,
  type HaltdProjectPatch,
  loadWorkspaceHaltdConfig,
  parseHaltdProjectYaml,
  toWorkspaceRelativePath,
  upsertHaltdLocalYaml,
  upsertHaltdProjectYaml,
} from "./projectConfigCore";
import type {
  InfoHostMessage,
  InfoSnapshot,
  InfoWebviewMessage,
  MemoryBuildBaseline,
  ProbeInventoryItem,
  SessionPulse,
} from "./shared/infoProtocol";
import type { ElfMemoryMap, PathsInfo, ProjectSummary, TargetDescription } from "./shared/protocol";
import type { SvdCacheManager } from "./svdCache";

const execFileAsync = promisify(execFile);
const BASELINE_KEY = "haltd.info.memoryBaseline.v1";

interface UndoEntry {
  filePath: string;
  previousContent: string | null;
}

function makeNonce(): string {
  return crypto.randomBytes(16).toString("base64");
}

function mapProbeRows(rows: ProbeRow[]): ProbeInventoryItem[] {
  return rows
    .filter((row) => !row.ambiguous)
    .map((row, idx) => {
      const selector = row.selector.trim() || row.serial?.trim() || "";
      const kind = row.kind;
      const transport = row.transport || "usb";
      const name = row.product.trim() || kind.toUpperCase();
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

export class InfoPanelProvider implements vscode.WebviewViewProvider, vscode.Disposable {
  private view: vscode.WebviewView | undefined;
  private pollTimer: NodeJS.Timeout | undefined;
  private lastUndo: UndoEntry | null = null;
  private cachedProbes: ProbeInventoryItem[] = [];
  private probesScannedLan = false;
  private loadingProbes = false;
  private loadingMap = false;
  private probesLoadedOnce = false;
  private refreshSeq = 0;
  private suppressWatcherUntil = 0;
  private latestSnapshot: InfoSnapshot | null = null;

  constructor(
    private readonly context: vscode.ExtensionContext,
    private readonly client: DataClient,
    private readonly getAdapterPath: () => string,
    private readonly svdCache: SvdCacheManager,
    private readonly diagnostics: DiagnosticsManager,
    private readonly onAddToLiveWatch: (expr: string) => Promise<void>,
  ) {}

  resolveWebviewView(webviewView: vscode.WebviewView): void {
    this.view = webviewView;
    webviewView.webview.options = {
      enableScripts: true,
      localResourceRoots: [vscode.Uri.joinPath(this.context.extensionUri, "dist")],
    };
    webviewView.webview.html = this.buildHtml(webviewView.webview);
    webviewView.webview.onDidReceiveMessage((msg: InfoWebviewMessage) => {
      void this.handleMessage(msg);
    });
    webviewView.onDidChangeVisibility(() => {
      if (webviewView.visible) {
        this.startPolling();
        void this.refreshAll(false);
      } else {
        this.stopPolling();
      }
    });
    webviewView.onDidDispose(() => {
      this.stopPolling();
      this.view = undefined;
    });
    this.startPolling();
  }

  async reveal(viewMode?: "overview" | "memmap"): Promise<void> {
    await vscode.commands.executeCommand("haltd.info.focus");
    if (viewMode) {
      this.post({ type: "view", view: viewMode });
    }
    void this.refreshAll(false);
  }

  scheduleRefresh(): void {
    if (this.view?.visible && Date.now() >= this.suppressWatcherUntil) {
      void this.refreshAll(false);
    }
  }

  private workspaceFolder(): vscode.WorkspaceFolder | undefined {
    return vscode.workspace.workspaceFolders?.[0];
  }

  private post(message: InfoHostMessage): void {
    void this.view?.webview.postMessage(message);
  }

  private buildHtml(webview: vscode.Webview): string {
    const nonce = makeNonce();
    const scriptUri = webview.asWebviewUri(
      vscode.Uri.joinPath(this.context.extensionUri, "dist", "infoApp.js"),
    );
    const styleUri = webview.asWebviewUri(
      vscode.Uri.joinPath(this.context.extensionUri, "dist", "infoApp.css"),
    );
    return `<!doctype html>
<html lang="${vscode.env.language}">
  <head>
    <meta charset="utf-8" />
    <meta name="viewport" content="width=device-width, initial-scale=1" />
    <meta http-equiv="Content-Security-Policy" content="default-src 'none'; style-src ${webview.cspSource} 'unsafe-inline'; script-src 'nonce-${nonce}';" />
    <link rel="stylesheet" href="${styleUri}" />
  </head>
  <body>
    <div id="app"></div>
    <script nonce="${nonce}" src="${scriptUri}"></script>
  </body>
</html>`;
  }

  private startPolling(): void {
    this.stopPolling();
    this.pollTimer = setInterval(() => {
      if (this.view?.visible) {
        void this.fetchSessionPulse().then((session) =>
          this.post({ type: "session", data: session }),
        );
      }
    }, 1500);
  }

  private stopPolling(): void {
    if (this.pollTimer) {
      clearInterval(this.pollTimer);
      this.pollTimer = undefined;
    }
  }

  private async runCliJson<T>(args: string[], cwd?: string): Promise<T | null> {
    try {
      const { stdout } = await execFileAsync(this.getAdapterPath(), [...args, "--json"], {
        cwd,
        timeout: 12000,
        maxBuffer: 16 * 1024 * 1024,
      });
      return JSON.parse(stdout) as T;
    } catch {
      return null;
    }
  }

  private async fetchProject(root: string): Promise<ProjectSummary | null> {
    let summary: ProjectSummary | null = null;
    let lastErr: string | null = null;
    if (this.client.connected) {
      try {
        summary = await this.client.call<ProjectSummary>("project.discover", { dir: root });
      } catch (err) {
        lastErr = err instanceof Error ? err.message : String(err);
      }
    }
    if (!summary) {
      try {
        const { stdout } = await execFileAsync(
          this.getAdapterPath(),
          ["project", "--dir", root, "--json"],
          { cwd: root, timeout: 12000, maxBuffer: 16 * 1024 * 1024 },
        );
        summary = JSON.parse(stdout) as ProjectSummary;
      } catch (err) {
        lastErr = err instanceof Error ? err.message : String(err);
      }
    }
    if (!summary) {
      const hasYaml =
        fs.existsSync(path.join(root, ".haltd", "project.yaml")) ||
        fs.existsSync(path.join(root, ".haltd", "local.yaml"));
      if (hasYaml && lastErr) {
        this.diagnostics.logWarn(`Info panel project.discover failed: ${lastErr}`);
        this.post({
          type: "toast",
          data: {
            message: vscode.l10n.t("Failed to read .haltd YAML: {0}", lastErr),
            canUndo: false,
            tone: "error",
          },
        });
      }
      return null;
    }
    // Backfill speedAuto if talking to an older running daemon that predates the field.
    if (summary.speedAuto === undefined) {
      const localCfg = loadWorkspaceHaltdConfig(root);
      summary.speedAuto =
        typeof localCfg.speed === "string" && localCfg.speed.trim().toLowerCase() === "auto";
    }
    return summary;
  }

  private async fetchTarget(
    device: string | null,
    family: string | null,
  ): Promise<TargetDescription | null> {
    if (!device) return null;
    if (this.client.connected) {
      try {
        return await this.client.call<TargetDescription>("target.describe", {
          device,
          ...(family ? { family } : {}),
        });
      } catch {
        // Fall back to CLI offline.
      }
    }
    return this.runCliJson<TargetDescription>(["devices", "--describe", device]);
  }

  private async fetchMemoryMap(
    elf: string | null,
    device: string | null,
    root: string,
  ): Promise<ElfMemoryMap | null> {
    if (!elf || !fs.existsSync(elf)) return null;
    if (this.client.connected) {
      try {
        return await this.client.call<ElfMemoryMap>("symbols.memoryMap", {
          elf,
          workspace: root,
          ...(device ? { device } : {}),
        });
      } catch {
        // Fall back to CLI offline.
      }
    }
    const args = ["symbols", elf, "--map"];
    if (device) args.push("--device", device);
    return this.runCliJson<ElfMemoryMap>(args, root);
  }

  private async fetchSessionPulse(): Promise<SessionPulse> {
    if (!this.client.connected) {
      return {
        connected: false,
        daemonOnline: false,
        state: "offline",
        probeKind: null,
        device: null,
        speedKhz: null,
        rateHz: null,
        capabilities: null,
        paths: null,
      };
    }
    try {
      const [status, paths] = await Promise.all([
        this.client.call<Record<string, unknown>>("session.status"),
        this.client.call<PathsInfo>("paths.info").catch(() => null),
      ]);
      const caps = status.capabilities as Record<string, unknown> | undefined;
      return {
        connected: Boolean(status.connected),
        daemonOnline: true,
        state: String(status.state ?? "idle"),
        probeKind: typeof status.probeKind === "string" ? status.probeKind : null,
        device: typeof status.device === "string" ? status.device : null,
        speedKhz: typeof status.speedKhz === "number" ? status.speedKhz : null,
        rateHz: typeof status.rateHz === "number" ? status.rateHz : null,
        capabilities: caps
          ? {
              hss: Boolean(caps.supportsHss ?? caps.hss),
              nativeRtt: Boolean(caps.supportsNativeRtt ?? caps.nativeRtt),
              flashBp: Boolean(caps.supportsFlashBreakpoints ?? caps.flashBp),
              hwBreakpoints: Number(caps.hwBreakpoints ?? 0),
            }
          : null,
        paths,
      };
    } catch {
      return {
        connected: false,
        daemonOnline: false,
        state: "offline",
        probeKind: null,
        device: null,
        speedKhz: null,
        rateHz: null,
        capabilities: null,
        paths: null,
      };
    }
  }

  private resolvePreviousBuild(
    root: string,
    map: ElfMemoryMap | null,
    elfMtimeMs: number | null,
  ): MemoryBuildBaseline | null {
    const key = `${BASELINE_KEY}:${root}`;
    const stored = this.context.workspaceState.get<{
      previous: MemoryBuildBaseline | null;
      current: MemoryBuildBaseline | null;
    }>(key);

    if (!map) return stored?.previous ?? null;
    const nextCurrent = buildBaselineFromMap(map, elfMtimeMs, root);
    if (!stored?.current) {
      void this.context.workspaceState.update(key, { previous: null, current: nextCurrent });
      return null;
    }
    const changed =
      stored.current.elfMtimeMs !== elfMtimeMs ||
      stored.current.flashBytes !== nextCurrent.flashBytes ||
      stored.current.ramBytes !== nextCurrent.ramBytes;
    if (changed) {
      void this.context.workspaceState.update(key, {
        previous: stored.current,
        current: nextCurrent,
      });
      return stored.current;
    }
    return stored.previous;
  }

  async refreshProbes(lan: boolean): Promise<void> {
    this.loadingProbes = true;
    this.emitCurrentSnapshot();
    try {
      const inv = await fetchProbeInventory(this.client, this.getAdapterPath(), lan);
      this.cachedProbes = mapProbeRows(inv.probes ?? []);
      this.probesScannedLan = lan;
    } catch (err) {
      this.diagnostics.logWarn(
        `Info panel probe scan failed: ${err instanceof Error ? err.message : String(err)}`,
      );
    } finally {
      this.probesLoadedOnce = true;
      this.loadingProbes = false;
      this.emitCurrentSnapshot();
    }
  }

  private async refreshConfig(): Promise<void> {
    const folder = this.workspaceFolder();
    if (!folder || !this.latestSnapshot) {
      await this.refreshAll(false);
      return;
    }
    const seq = ++this.refreshSeq;
    const root = folder.uri.fsPath;
    const [project, session] = await Promise.all([
      this.fetchProject(root),
      this.fetchSessionPulse(),
    ]);
    if (seq !== this.refreshSeq) return;
    if (!project) return;
    this.latestSnapshot = {
      ...this.latestSnapshot,
      locale: vscode.env.language,
      project,
      session,
    };
    this.emitCurrentSnapshot();
  }

  async refreshAll(rescanProbes = true): Promise<void> {
    const seq = ++this.refreshSeq;
    const folder = this.workspaceFolder();
    const session = await this.fetchSessionPulse();
    if (seq !== this.refreshSeq) return;
    if (!folder) {
      this.latestSnapshot = {
        locale: vscode.env.language,
        workspaceName: null,
        workspaceRoot: null,
        project: null,
        target: null,
        memoryMap: null,
        previousBuild: null,
        probes: this.cachedProbes,
        probesScannedLan: this.probesScannedLan,
        svdStatus: "missing",
        svdResolvedPath: null,
        session,
        loadingProbes: this.loadingProbes,
        loadingMap: false,
        error: null,
      };
      this.emitCurrentSnapshot();
      return;
    }

    const root = folder.uri.fsPath;
    if (rescanProbes || !this.probesLoadedOnce) {
      void this.refreshProbes(false);
    }

    this.loadingMap = true;
    const project = await this.fetchProject(root);
    if (seq !== this.refreshSeq) {
      this.loadingMap = false;
      return;
    }
    const device = project?.device ?? null;
    const [target, memoryMap] = await Promise.all([
      this.fetchTarget(device, project?.family ?? null),
      this.fetchMemoryMap(project?.elf ?? null, device, root),
    ]);
    this.loadingMap = false;
    if (seq !== this.refreshSeq) return;

    const svdConfigured = project?.svd && fs.existsSync(project.svd) ? project.svd : null;
    const svdCached = !svdConfigured && device ? (this.svdCache.findLocal(device) ?? null) : null;
    const svdStatus = svdConfigured ? "configured" : svdCached ? "cached" : "missing";
    const previousBuild = this.resolvePreviousBuild(root, memoryMap, project?.elfMtimeMs ?? null);

    this.latestSnapshot = {
      locale: vscode.env.language,
      workspaceName: folder.name,
      workspaceRoot: root,
      project,
      target,
      memoryMap,
      previousBuild,
      probes: this.cachedProbes,
      probesScannedLan: this.probesScannedLan,
      svdStatus,
      svdResolvedPath: svdConfigured ?? svdCached,
      session,
      loadingProbes: this.loadingProbes,
      loadingMap: false,
      error: null,
    };
    this.emitCurrentSnapshot();
  }

  private emitCurrentSnapshot(): void {
    if (!this.latestSnapshot) return;
    this.latestSnapshot = {
      ...this.latestSnapshot,
      probes: this.cachedProbes,
      probesScannedLan: this.probesScannedLan,
      loadingProbes: this.loadingProbes,
      loadingMap: this.loadingMap,
    };
    this.post({ type: "snapshot", data: this.latestSnapshot });
  }

  private applyProjectPatch(root: string, patch: HaltdProjectPatch): void {
    const haltdDir = path.join(root, ".haltd");
    const yamlPath = path.join(haltdDir, "project.yaml");
    const localPath = path.join(haltdDir, "local.yaml");
    fs.mkdirSync(haltdDir, { recursive: true });
    ensureHaltdGitignore(root);

    // If .haltd/local.yaml currently overrides an edited target field, update local.yaml
    // so the machine-local override does not silently shadow the user's change.
    const localText = fs.existsSync(localPath) ? fs.readFileSync(localPath, "utf8") : null;
    const localParsed = localText ? parseHaltdProjectYaml(localText) : {};
    const localPatch: HaltdLocalPatch = {};
    const projectPatch: HaltdProjectPatch = { ...patch };
    if (patch.speed !== undefined && localParsed.speed !== undefined) {
      localPatch.speed = patch.speed;
      delete projectPatch.speed;
    }
    if (patch.elf !== undefined && localParsed.elf !== undefined) {
      localPatch.elf = patch.elf;
      delete projectPatch.elf;
    }
    if (patch.flash !== undefined && localParsed.flash !== undefined) {
      localPatch.flash = patch.flash;
      delete projectPatch.flash;
    }
    if (patch.runToMain !== undefined && localParsed.runToMain !== undefined) {
      localPatch.runToMain = patch.runToMain;
      delete projectPatch.runToMain;
    }

    const hasLocalEdit = Object.keys(localPatch).length > 0;
    const hasProjectEdit = Object.values(projectPatch).some((v) => v !== undefined);
    let wroteFile: "project" | "local" | null = null;

    if (hasLocalEdit) {
      const res = upsertHaltdLocalYaml(localText ?? undefined, localPatch);
      if (res.changed || localText === null) {
        this.lastUndo = { filePath: localPath, previousContent: localText };
        this.suppressWatcherUntil = Date.now() + 1200;
        fs.writeFileSync(localPath, res.text, "utf8");
        wroteFile = "local";
      }
    }
    if (hasProjectEdit) {
      const previous = fs.existsSync(yamlPath) ? fs.readFileSync(yamlPath, "utf8") : null;
      const result = upsertHaltdProjectYaml(previous ?? undefined, projectPatch);
      if (result.changed || previous === null) {
        this.lastUndo = { filePath: yamlPath, previousContent: previous };
        this.suppressWatcherUntil = Date.now() + 1200;
        fs.writeFileSync(yamlPath, result.text, "utf8");
        wroteFile = "project";
      }
    }
    if (!wroteFile) return;
    this.post({
      type: "toast",
      data: {
        message:
          wroteFile === "local"
            ? vscode.l10n.t("Synced to .haltd/local.yaml")
            : vscode.l10n.t("Synced to .haltd/project.yaml"),
        canUndo: true,
        tone: "ok",
      },
    });
  }

  private applyProbeSelection(root: string, kind: string, selector: string): void {
    const validKind: Selection["kind"] =
      kind === "jlink" || kind === "xrdap" || kind === "probe-rs" ? kind : "auto";
    const planned = planProbeEdit(root, {
      kind: validKind,
      selector: validKind === "auto" ? "" : selector,
    });
    const previous = fs.existsSync(planned.file) ? fs.readFileSync(planned.file, "utf8") : null;
    ensureHaltdGitignore(root);
    this.suppressWatcherUntil = Date.now() + 1200;
    planned.save();
    this.lastUndo = {
      filePath: planned.file,
      previousContent: previous,
    };
    this.post({
      type: "toast",
      data: {
        message: vscode.l10n.t("Synced to .haltd/local.yaml"),
        canUndo: true,
        tone: "ok",
      },
    });
  }

  private async handleMessage(msg: InfoWebviewMessage): Promise<void> {
    const folder = this.workspaceFolder();
    const root = folder?.uri.fsPath;
    try {
      switch (msg.type) {
        case "ready":
          await this.refreshAll(true);
          break;
        case "refreshAll":
          await this.refreshAll(true);
          break;
        case "refreshProbes":
          await this.refreshProbes(msg.lan);
          break;
        case "selectProbe":
          if (!root) return;
          this.applyProbeSelection(root, msg.kind, msg.selector);
          await this.refreshConfig();
          break;
        case "openProbeWizard":
          await vscode.commands.executeCommand("haltd.selectProbe", folder);
          await this.refreshConfig();
          break;
        case "openDevicePicker":
          await vscode.commands.executeCommand("haltd.selectDevice");
          await this.refreshAll(false);
          break;
        case "selectElf":
          if (!root) return;
          this.applyProjectPatch(root, { elf: toWorkspaceRelativePath(root, msg.path) });
          await this.refreshAll(false);
          break;
        case "browseElf": {
          if (!root) return;
          const uris = await vscode.window.showOpenDialog({
            defaultUri: vscode.Uri.file(root),
            canSelectMany: false,
            filters: { "ARM Firmware ELF": ["elf", "axf"] },
          });
          if (uris?.[0]) {
            this.applyProjectPatch(root, {
              elf: toWorkspaceRelativePath(root, uris[0].fsPath),
            });
            await this.refreshAll(false);
          }
          break;
        }
        case "setSpeed":
          if (!root) return;
          this.applyProjectPatch(root, { speed: msg.speed });
          await this.refreshConfig();
          break;
        case "setFlash":
          if (!root) return;
          this.applyProjectPatch(root, { flash: msg.flash });
          await this.refreshConfig();
          break;
        case "setDebugFlag":
          if (!root) return;
          this.applyProjectPatch(root, { [msg.key]: msg.value });
          await this.refreshConfig();
          break;
        case "setFreezeOnHalt":
          if (!root) return;
          this.applyProjectPatch(root, { freezeOnHalt: msg.peripherals });
          await this.refreshConfig();
          break;
        case "undoLastWrite": {
          const entry = this.lastUndo;
          if (!entry) return;
          this.lastUndo = null;
          this.suppressWatcherUntil = Date.now() + 1200;
          if (entry.previousContent === null) {
            if (fs.existsSync(entry.filePath)) fs.unlinkSync(entry.filePath);
          } else {
            fs.writeFileSync(entry.filePath, entry.previousContent, "utf8");
          }
          await this.refreshAll(false);
          break;
        }
        case "fetchSvd":
          await vscode.commands.executeCommand("haltd.fetchSvd");
          await this.refreshAll(false);
          break;
        case "openConfigureWizard":
          await vscode.commands.executeCommand("haltd.configureProject");
          await this.refreshAll(false);
          break;
        case "openYaml": {
          if (!root) return;
          const file = path.join(
            root,
            ".haltd",
            msg.which === "local" ? "local.yaml" : "project.yaml",
          );
          if (!fs.existsSync(file)) {
            if (msg.which === "project") {
              await vscode.commands.executeCommand("haltd.configureProject");
              return;
            }
            fs.mkdirSync(path.dirname(file), { recursive: true });
            fs.writeFileSync(file, "# Machine-local Haltd overrides (gitignored)\n", "utf8");
          }
          const doc = await vscode.workspace.openTextDocument(vscode.Uri.file(file));
          await vscode.window.showTextDocument(doc, { preview: false });
          break;
        }
        case "openServeLog": {
          const logPath = this.latestSnapshot?.session.paths?.serveLog;
          if (logPath && fs.existsSync(logPath)) {
            const doc = await vscode.workspace.openTextDocument(vscode.Uri.file(logPath));
            await vscode.window.showTextDocument(doc, { preview: true });
          } else {
            this.diagnostics.outputChannel.show(true);
          }
          break;
        }
        case "copyDiagnostics": {
          const report = await this.diagnostics.collectDiagnosticsMarkdown();
          await vscode.env.clipboard.writeText(report);
          this.post({
            type: "toast",
            data: {
              message: vscode.l10n.t("Haltd: Diagnostics copied to clipboard"),
              canUndo: false,
              tone: "ok",
            },
          });
          break;
        }
        case "buildAndReload":
          await vscode.commands.executeCommand("haltd.buildAndReload");
          break;
        case "jumpToSource": {
          const targetFile = path.isAbsolute(msg.file)
            ? msg.file
            : root
              ? path.join(root, msg.file)
              : msg.file;
          if (fs.existsSync(targetFile)) {
            const doc = await vscode.workspace.openTextDocument(vscode.Uri.file(targetFile));
            const lineIdx = Math.max(0, (msg.line ?? 1) - 1);
            const pos = new vscode.Position(lineIdx, 0);
            await vscode.window.showTextDocument(doc, {
              selection: new vscode.Range(pos, pos),
              preview: true,
            });
          }
          break;
        }
        case "addToLiveWatch":
          await this.onAddToLiveWatch(msg.expr);
          break;
      }
    } catch (error) {
      this.post({
        type: "toast",
        data: {
          message: error instanceof Error ? error.message : String(error),
          canUndo: false,
          tone: "error",
        },
      });
    }
  }

  dispose(): void {
    this.stopPolling();
  }
}
