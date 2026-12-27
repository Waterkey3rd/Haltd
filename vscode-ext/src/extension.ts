import * as path from "path";
import * as vscode from "vscode";
import { BackendPanel } from "./backendPanel";
import {
  addToTimelineByHss,
  autoApplyActivePresetOnBind,
  buildAndReload,
  chooseExpression,
  runFetchSvd,
  runLoadTimelinePreset,
  runOpenTimeline,
  runToggleRecording,
} from "./commands/buildReload";
import { BACKEND_PORT, DataClient } from "./dataClient";
import {
  AdapterFactory,
  adapterPath,
  ConfigurationProvider,
  DEBUG_TYPE,
  isDebugSessionActive,
  runEnsureDaemon,
} from "./debugSession";
import {
  describeCycles,
  type PeripheralNode,
  PeripheralsView,
  showFault,
  TasksView,
} from "./debugViews";
import { DeviceCatalog, registerDeviceAssist } from "./deviceAssist";
import { DiagnosticsManager } from "./errors";
import { resolveEditorExpression } from "./exprExtract";
import { InfoPanelProvider } from "./infoPanel";
import { LiveWatchController } from "./liveWatch";
import { OfflineSymbolResolver } from "./offlineSymbols";
import { maybePromptFirstRunWalkthrough, refreshProjectConfiguredContext } from "./onboarding";
import { selectProbe } from "./probePicker";
import { syncLegacyVscodeToHaltd } from "./projectConfigCore";
import { runConfigureProject } from "./projectSetup";
import { RttTerminal } from "./rttTerminal";
import type {
  PathsInfo,
  RecordingStateNotification,
  SessionDisconnectedNotification,
} from "./shared/protocol";
import { StatusBar } from "./statusBar";
import { SvdCacheManager } from "./svdCache";
import { hideBuiltInWatch, type VariableContext, WatchTakeover } from "./watchTakeover";

const BACKEND_URL = `http://127.0.0.1:${BACKEND_PORT}/timeline`;
const RTT_URL = `http://127.0.0.1:${BACKEND_PORT}/rtt`;

export { adapterPath };

export function activate(context: vscode.ExtensionContext): void {
  const client = new DataClient(() => runEnsureDaemon(context.extensionPath));
  const diagnostics = new DiagnosticsManager(
    context,
    () => adapterPath(context.extensionPath),
    client,
  );
  const report = (error: unknown, source = "Command"): void => {
    void diagnostics.reportError(error, source);
  };
  const catalog = new DeviceCatalog(
    context.extensionPath,
    () => adapterPath(context.extensionPath),
    client,
  );
  const svdCache = new SvdCacheManager(
    (msg) => diagnostics.logInfo(msg),
    client,
    () => adapterPath(context.extensionPath),
  );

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
  const offlineSymbols = new OfflineSymbolResolver(
    () => adapterPath(context.extensionPath),
    client,
  );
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
  const infoPanel = new InfoPanelProvider(
    context,
    client,
    () => adapterPath(context.extensionPath),
    svdCache,
    diagnostics,
    async (expr) => {
      if (isDebugSessionActive()) {
        client.start();
      }
      await liveWatch.add(expr, true);
    },
  );
  const liveWatchButton = vscode.window.createStatusBarItem(vscode.StatusBarAlignment.Left, 50);
  liveWatchButton.text = "$(eye) Live Watch";
  liveWatchButton.tooltip = vscode.l10n.t("Open the Haltd Live Watch panel");
  liveWatchButton.command = "haltd.openLiveWatch";
  const timelineButton = vscode.window.createStatusBarItem(vscode.StatusBarAlignment.Left, 49);
  timelineButton.text = "$(graph-line) Timeline";
  timelineButton.tooltip = vscode.l10n.t("Open the Haltd Timeline");
  timelineButton.command = "haltd.openTimeline";
  const rttButton = vscode.window.createStatusBarItem(vscode.StatusBarAlignment.Left, 48);
  rttButton.text = "$(terminal) RTT";
  rttButton.tooltip = vscode.l10n.t("Open the RTT terminal");
  rttButton.command = "haltd.openRttTerminal";
  const peripherals = new PeripheralsView();
  const tasks = new TasksView();
  const cyclesItem = vscode.window.createStatusBarItem(vscode.StatusBarAlignment.Left, 47);
  cyclesItem.tooltip = vscode.l10n.t("Cycles the core ran between the last two stops");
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
            vscode.l10n.t(
              "Haltd: Synced .vscode/launch.json for {0} to .haltd/project.yaml",
              folder.name,
            ),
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
  const projectYamlWatcher = vscode.workspace.createFileSystemWatcher(
    "**/.haltd/{project,local}.yaml",
  );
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
      infoPanel.scheduleRefresh();
    }, 500);
  };
  const syncLaunchUriToHaltd = (uri: vscode.Uri) => {
    const folder = vscode.workspace.getWorkspaceFolder(uri);
    if (folder) {
      try {
        const res = syncLegacyVscodeToHaltd(folder.uri.fsPath);
        if (res.synced) {
          diagnostics.logInfo(
            `Synced launch.json changes to .haltd: ${res.addedFields.join(", ")}`,
          );
        }
      } catch {
        // Ignore transient invalid JSONC while user is editing launch.json
      }
    }
    scheduleOfflineElfRefresh();
  };
  void refreshProjectConfiguredContext().then((configured) =>
    maybePromptFirstRunWalkthrough(context, configured),
  );
  const onProjectYamlMutated = () => {
    void refreshProjectConfiguredContext();
    scheduleOfflineElfRefresh();
  };
  elfWatcher.onDidChange(scheduleOfflineElfRefresh);
  elfWatcher.onDidCreate(scheduleOfflineElfRefresh);
  elfWatcher.onDidDelete(scheduleOfflineElfRefresh);
  projectYamlWatcher.onDidChange(onProjectYamlMutated);
  projectYamlWatcher.onDidCreate(onProjectYamlMutated);
  projectYamlWatcher.onDidDelete(onProjectYamlMutated);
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
  const takeover = new WatchTakeover((item) =>
    addFromDebugger(item).catch((e) => report(e, "Add to Watch")),
  );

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
      ? vscode.l10n.t(
          " ({0} segment(s), {1}s preserved)",
          String(note.rolling.segments),
          note.rolling.spanSecs.toFixed(1),
        )
      : note.savedPath
        ? vscode.l10n.t(" (saved to {0})", path.basename(note.savedPath))
        : "";
    const openTimelineBtn = vscode.l10n.t("Open Timeline");
    void vscode.window
      .showWarningMessage(
        vscode.l10n.t(
          "Haltd: Probe disconnected{0}. Waveforms remain available in Timeline.",
          extra,
        ),
        openTimelineBtn,
      )
      .then((choice) => {
        if (choice === openTimelineBtn) {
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
    infoPanel,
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
    vscode.window.registerWebviewViewProvider("haltd.info", infoPanel, {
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
    vscode.debug.registerDebugAdapterDescriptorFactory(
      DEBUG_TYPE,
      new AdapterFactory(context.extensionPath),
    ),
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
    vscode.commands.registerCommand("haltd.buildAndReload", () =>
      buildAndReload(status, diagnostics),
    ),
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
    vscode.commands.registerCommand("haltd.selectProbe", (folder?: vscode.WorkspaceFolder) =>
      selectProbe(client, adapterPath(context.extensionPath), folder).catch((e) =>
        report(e, "Select Debug Probe"),
      ),
    ),
    vscode.commands.registerCommand("haltd.configureProject", () =>
      runConfigureProject(catalog, svdCache, (msg) => diagnostics.logInfo(msg)).catch((e) =>
        report(e, "Configure Project"),
      ),
    ),
    vscode.commands.registerCommand("haltd.fetchSvd", () =>
      runFetchSvd(catalog, svdCache, peripherals, report),
    ),
    vscode.commands.registerCommand(
      "haltd.addToWatch",
      async (item?: VariableContext | vscode.Uri) => {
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
      },
    ),
    vscode.commands.registerCommand("haltd.addSelectionToWatch", () =>
      addFromDebugger().catch((e) => report(e, "Add Selection to Watch")),
    ),
    vscode.commands.registerCommand("haltd.openLiveWatch", () =>
      liveWatch.revealPanel(false).catch((e) => report(e, "Open Live Watch")),
    ),
    vscode.commands.registerCommand("haltd.openInfo", (view?: "overview" | "memmap") =>
      infoPanel.reveal(view).catch((e) => report(e, "Open Haltd Info")),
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
    vscode.commands.registerCommand("haltd.loadTimelinePreset", () =>
      runLoadTimelinePreset(client, timeline, report),
    ),
    vscode.commands.registerCommand("haltd.openTimeline", () =>
      runOpenTimeline(client, timeline).catch((e) => report(e, "Open Timeline")),
    ),
    vscode.commands.registerCommand("haltd.openRttTerminal", (channel?: number) =>
      rttTerminal.show(channel).catch((e) => report(e, "Open RTT Terminal")),
    ),
    vscode.commands.registerCommand("haltd.openRttPanel", () => {
      const ws = vscode.workspace.workspaceFolders?.[0]?.uri.fsPath;
      return rttPanel
        .show(ws ? { workspace: ws } : undefined)
        .catch((e) => report(e, "Open RTT Panel"));
    }),
    vscode.commands.registerCommand("haltd.openTimelineInBrowser", () => {
      const ws = vscode.workspace.workspaceFolders?.[0]?.uri.fsPath;
      const target = ws
        ? `${BACKEND_URL}/timeline?workspace=${encodeURIComponent(ws)}`
        : BACKEND_URL;
      return vscode.env.openExternal(vscode.Uri.parse(target));
    }),
    vscode.commands.registerCommand("haltd.startRecording", () =>
      runToggleRecording(
        client,
        {
          get: () => recordingState,
          set: (next) => {
            recordingState = next;
          },
        },
        report,
      ),
    ),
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
