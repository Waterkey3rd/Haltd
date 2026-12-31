import * as vscode from "vscode";
import { BackendPanel, BackendViewProvider } from "./backendPanel";
import { StopTracker } from "./brokerSession";
import { type PackageManifestMeta, resolveChannelConfig } from "./channelConfig";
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
import { DataClient } from "./dataClient";
import {
  AdapterFactory,
  adapterPath,
  ConfigurationProvider,
  DEBUG_TYPE,
  isDebugSessionActive,
  primaryWorkspaceRoot,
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
import { createHostBridgeHandler } from "./hostActions";
import { LiveWatchHost } from "./liveWatchHost";
import { maybePromptFirstRunWalkthrough, refreshProjectConfiguredContext } from "./onboarding";
import { selectProbe } from "./probePicker";
import { resolveOfflineSymbols } from "./projectConfigClient";
import { runConfigureProject } from "./projectSetup";
import { RttTerminal } from "./rttTerminal";
import type { PathsInfo, SessionDisconnectedNotification } from "./shared/protocol";
import { StatusBar } from "./statusBar";
import { SvdCacheManager } from "./svdCache";
import { hideBuiltInWatch, type VariableContext, WatchTakeover } from "./watchTakeover";

export { adapterPath };

function makeStatusBtn(priority: number, text: string, tooltip: string, command?: string) {
  const item = vscode.window.createStatusBarItem(vscode.StatusBarAlignment.Left, priority);
  item.text = text;
  item.tooltip = tooltip;
  if (command) item.command = command;
  return item;
}

function watchGlob(pattern: string, onEvent: () => void): vscode.FileSystemWatcher {
  const w = vscode.workspace.createFileSystemWatcher(pattern);
  w.onDidChange(onEvent);
  w.onDidCreate(onEvent);
  w.onDidDelete(onEvent);
  return w;
}

export function activate(context: vscode.ExtensionContext): void {
  const channel = resolveChannelConfig(context.extension.packageJSON as PackageManifestMeta);
  const getAdapter = () => adapterPath(context.extensionPath);
  const getExpectedBuildId = (): string | undefined => {
    const configured = vscode.workspace
      .getConfiguration("haltd")
      .get<string>("path", "haltd")
      .trim();
    return configured && configured !== "haltd" && configured.toLowerCase() !== "haltd.exe"
      ? undefined
      : channel.expectedBuildId;
  };
  const client = new DataClient(
    () => runEnsureDaemon(context.extensionPath, channel),
    channel.httpPort,
    channel.channel,
    { protocolVersion: channel.expectedProtocolVersion, getBuildId: getExpectedBuildId },
  );
  const diagnostics = new DiagnosticsManager(context, getAdapter, client, channel);
  const report = (error: unknown, source = "Command"): void => {
    void diagnostics.reportError(error, source);
  };
  const catalog = new DeviceCatalog(context.extensionPath, getAdapter, client);
  const svdCache = new SvdCacheManager((msg) => diagnostics.logInfo(msg), client, getAdapter);

  registerDeviceAssist(
    context,
    getAdapter,
    report,
    catalog,
    (entry) => {
      if (svdCache.autoDownloadEnabled()) {
        void svdCache.ensureForDevice(entry.name, { manufacturer: entry.manufacturer });
      }
    },
    client,
  );

  const offlineResolve = (candidates: string[]) =>
    resolveOfflineSymbols(client, primaryWorkspaceRoot(), candidates);
  const status = new StatusBar(client);
  const rttTerminal = new RttTerminal(client, report);

  let timeline!: BackendPanel;
  let liveWatch!: LiveWatchHost;
  const hostBridgeHandler = createHostBridgeHandler({
    client,
    diagnostics,
    onAddToLiveWatch: async (expr) => {
      if (isDebugSessionActive()) client.start();
      await liveWatch.add(expr, true);
    },
    onAddToTimeline: async (exprs) => {
      for (const expr of exprs) await addToTimelineByHss(client, expr, timeline);
    },
    onPopOutLiveWatch: () => liveWatch.popOut(),
    onDockLiveWatch: () => liveWatch.dockToPanel(),
  });

  timeline = new BackendPanel("Timeline", channel.timelineUrl, client, report, {
    onHostMessage: hostBridgeHandler,
  });
  const rttPanel = new BackendPanel("RTT", channel.rttUrl, client, report, {
    onHostMessage: hostBridgeHandler,
  });
  liveWatch = new LiveWatchHost(
    context.extensionUri,
    channel.watchUrl,
    client,
    hostBridgeHandler,
    report,
  );
  const infoView = new BackendViewProvider(
    "haltd.info",
    channel.infoUrl,
    client,
    hostBridgeHandler,
    report,
  );

  const statusBtns = [
    makeStatusBtn(
      50,
      "$(eye) Live Watch",
      vscode.l10n.t("Open the Haltd Live Watch panel"),
      "haltd.openLiveWatch",
    ),
    makeStatusBtn(
      49,
      "$(graph-line) Timeline",
      vscode.l10n.t("Open the Haltd Timeline"),
      "haltd.openTimeline",
    ),
    makeStatusBtn(
      48,
      "$(terminal) RTT",
      vscode.l10n.t("Open the RTT terminal"),
      "haltd.openRttTerminal",
    ),
  ];
  const cyclesItem = makeStatusBtn(
    47,
    "",
    vscode.l10n.t("Cycles the core ran between the last two stops"),
  );
  const peripherals = new PeripheralsView(client);
  const tasks = new TasksView();
  let hidePending = false;
  let boundSeen = false;
  let presetAutoApplied = false;

  const maybeAutoApplyPreset = () => {
    if (!boundSeen || presetAutoApplied || !client.connected || !isDebugSessionActive()) return;
    presetAutoApplied = true;
    void autoApplyActivePresetOnBind(client, diagnostics).catch((e) =>
      report(e, "Load Active Timeline Preset"),
    );
  };

  let elfWatchTimer: NodeJS.Timeout | undefined;
  const scheduleWorkspaceRefresh = () => {
    if (elfWatchTimer) clearTimeout(elfWatchTimer);
    elfWatchTimer = setTimeout(() => {
      elfWatchTimer = undefined;
      liveWatch.refresh();
      infoView.refresh();
    }, 500);
  };
  void refreshProjectConfiguredContext().then((configured) =>
    maybePromptFirstRunWalkthrough(context, configured, channel.extensionId),
  );
  const watchers = [
    watchGlob("**/*.{elf,axf}", scheduleWorkspaceRefresh),
    watchGlob("**/.haltd/{project,local}.yaml", () => {
      void refreshProjectConfiguredContext();
      scheduleWorkspaceRefresh();
    }),
    watchGlob("**/.vscode/launch.json", scheduleWorkspaceRefresh),
  ];

  const addFromDebugger = async (item?: VariableContext) => {
    const expression = await chooseExpression(client, item, offlineResolve);
    if (expression) {
      if (isDebugSessionActive()) client.start();
      await liveWatch.add(expression, true);
    }
  };
  const takeover = new WatchTakeover((item) =>
    addFromDebugger(item).catch((e) => report(e, "Add to Watch")),
  );

  client.on("disconnected", (note: SessionDisconnectedNotification) => {
    diagnostics.logInfo(`Probe disconnected: ${note.reason}`);
    const openTimelineBtn = vscode.l10n.t("Open Timeline");
    void vscode.window
      .showWarningMessage(
        vscode.l10n.t(
          "Haltd: Probe disconnected{0}. Waveforms remain available in Timeline.",
          `: ${note.reason}`,
        ),
        openTimelineBtn,
      )
      .then(
        (c) => c === openTimelineBtn && void vscode.commands.executeCommand("haltd.openTimeline"),
      );
  });
  client.on("open", () => {
    diagnostics.logInfo("WebSocket 数据通道已连接");
    if (client.hasOperator) peripherals.refresh();
    void client
      .call<PathsInfo>("paths.info")
      .then((info) => diagnostics.setServeLogPath(info.serveLog))
      .catch(() => undefined);
    maybeAutoApplyPreset();
  });
  client.on("close", (info) => diagnostics.recordWsClose(info));

  const runStateTracker: vscode.DebugAdapterTrackerFactory = {
    createDebugAdapterTracker: (session) => {
      const stops = new StopTracker();
      return {
        onWillReceiveMessage: (raw: unknown) => {
          const msg = raw as { type?: string; command?: string; seq: number };
          if (msg?.type === "request" && msg.command) stops.begin(msg.command, msg.seq);
        },
        onDidSendMessage: (raw: unknown) => {
          const msg = raw as {
            type?: string;
            event?: string;
            command?: string;
            success?: boolean;
            body?: { haltdStopId?: number; haltdCancelRequested?: boolean; requestId?: number };
          };
          if (msg?.type === "event") {
            if (msg.event === "stopped") {
              if (stops.stop(msg.body?.haltdStopId)) status.cancellation(false);
            } else if (msg.event === "terminated") stops.end();
            else if (msg.event === "continued") stops.continued();
          } else if (msg?.type === "response") {
            if (
              msg.success &&
              msg.body?.haltdCancelRequested &&
              stops.acknowledged(msg.body.requestId)
            ) {
              status.cancellation(true);
            }
            if (
              msg.success &&
              ["configurationDone", "restart", "haltd/reload"].includes(msg.command ?? "")
            ) {
              const key = session.configuration.webControl;
              client.setOperator(typeof key === "string" ? key : undefined);
              peripherals.refresh();
            }
            if (msg.command === "configurationDone" && msg.success !== false) {
              setTimeout(() => liveWatch.revealOnDebugStart(), 120);
            }
          }
        },
      };
    },
  };

  const cmd = (id: string, fn: (...args: never[]) => unknown, label?: string) =>
    vscode.commands.registerCommand(id, async (...args: unknown[]) => {
      try {
        await (fn as (...a: unknown[]) => unknown)(...args);
      } catch (e) {
        report(e, label ?? id);
      }
    });

  context.subscriptions.push(
    diagnostics,
    status,
    liveWatch,
    infoView,
    ...statusBtns,
    takeover,
    cyclesItem,
    ...watchers,
    {
      dispose: () => {
        if (elfWatchTimer) clearTimeout(elfWatchTimer);
        client.stop();
      },
    },
    vscode.window.registerWebviewViewProvider("haltd.liveWatch", liveWatch, {
      webviewOptions: { retainContextWhenHidden: true },
    }),
    vscode.window.registerWebviewViewProvider("haltd.info", infoView, {
      webviewOptions: { retainContextWhenHidden: true },
    }),
    vscode.window.registerTreeDataProvider("haltd.peripherals", peripherals),
    vscode.window.registerTreeDataProvider("haltd.tasks", tasks),
    vscode.debug.onDidChangeActiveStackItem((stackItem) => {
      if (hidePending && stackItem) {
        hidePending = false;
        hideBuiltInWatch();
      }
      if (stackItem && isDebugSessionActive()) {
        peripherals.refresh();
        tasks.refresh();
      }
    }),
    vscode.debug.registerDebugConfigurationProvider(
      DEBUG_TYPE,
      new ConfigurationProvider(diagnostics, catalog, svdCache, peripherals, client, getAdapter),
    ),
    vscode.debug.registerDebugAdapterTrackerFactory(DEBUG_TYPE, diagnostics.createTrackerFactory()),
    vscode.debug.registerDebugAdapterTrackerFactory(DEBUG_TYPE, runStateTracker),
    vscode.debug.registerDebugAdapterDescriptorFactory(
      DEBUG_TYPE,
      new AdapterFactory(context.extensionPath, channel),
    ),
    vscode.debug.onDidStartDebugSession((session) => {
      if (session.type !== DEBUG_TYPE) return;
      boundSeen = presetAutoApplied = false;
      status.connected(session);
      for (const b of statusBtns) b.show();
      client.start();
      takeover.start();
      hidePending = true;
      hideBuiltInWatch();
    }),
    vscode.debug.onDidTerminateDebugSession((session) => {
      if (session.type !== DEBUG_TYPE) return;
      boundSeen = presetAutoApplied = false;
      client.setOperator();
      status.hide();
      for (const b of statusBtns) b.hide();
      takeover.dispose();
      cyclesItem.hide();
      peripherals.clear();
      tasks.refresh();
      liveWatch.refresh();
    }),
    vscode.debug.onDidReceiveDebugSessionCustomEvent((event) => {
      if (event.event === "haltd/bound" || event.event === "haltd/reloaded") {
        liveWatch.refresh();
        infoView.refresh();
        if (event.event === "haltd/bound") {
          boundSeen = true;
          liveWatch.revealOnDebugStart();
          maybeAutoApplyPreset();
        }
      } else if (event.event === "haltd/fault") void showFault(event.body, diagnostics);
      else if (event.event === "haltd/cycles") {
        cyclesItem.text = describeCycles(event.body);
        cyclesItem.show();
      }
    }),
    cmd("haltd.buildAndReload", () => buildAndReload(status, diagnostics)),
    cmd("haltd.refreshPeripherals", () => peripherals.refresh()),
    cmd("haltd.refreshTasks", () => tasks.refresh()),
    cmd(
      "haltd.readRegister",
      (node: PeripheralNode) => node.kind === "register" && peripherals.readRegister(node),
      "Read Peripheral Register",
    ),
    cmd(
      "haltd.writePeripheral",
      (node: PeripheralNode) => node.kind !== "peripheral" && peripherals.write(node),
      "Write Peripheral",
    ),
    cmd(
      "haltd.selectProbe",
      (folder?: vscode.WorkspaceFolder) => selectProbe(client, getAdapter(), folder),
      "Select Debug Probe",
    ),
    cmd(
      "haltd.configureProject",
      () =>
        runConfigureProject(catalog, svdCache, (m) => diagnostics.logInfo(m), getAdapter, client),
      "Configure Project",
    ),
    cmd("haltd.fetchSvd", () => runFetchSvd(catalog, svdCache, peripherals, report)),
    cmd(
      "haltd.addToWatch",
      async (item?: VariableContext | vscode.Uri) => {
        const fromVars = (item as VariableContext | undefined)?.variable;
        const varExpr = fromVars?.evaluateName ?? fromVars?.name;
        if (varExpr) {
          if (isDebugSessionActive()) client.start();
          return liveWatch.add(varExpr, true);
        }
        const editor = vscode.window.activeTextEditor;
        if (editor && (item instanceof vscode.Uri || (Boolean(item) && isDebugSessionActive()))) {
          const expr = await resolveEditorExpression(editor, client, offlineResolve);
          if (expr) {
            if (isDebugSessionActive()) client.start();
            return liveWatch.add(expr, true);
          }
        }
        await liveWatch.focusInputOrReveal();
      },
      "Add to Watch",
    ),
    cmd("haltd.addSelectionToWatch", () => addFromDebugger(), "Add Selection to Watch"),
    cmd("haltd.openLiveWatch", () => liveWatch.revealPanel(false), "Open Live Watch"),
    cmd(
      "haltd.openInfo",
      async (view?: "overview" | "memmap") => {
        await infoView.reveal(false);
        if (view) infoView.postMessage({ type: "haltd:info-view", view });
      },
      "Open Haltd Info",
    ),
    cmd("haltd.popOutLiveWatch", () => liveWatch.popOut(), "Pop Out Live Watch"),
    cmd("haltd.dockLiveWatchToPanel", () => liveWatch.dockToPanel(), "Dock Live Watch"),
    cmd(
      "haltd.configureWatchColumns",
      () => liveWatch.configureColumnsPicker(),
      "Configure Live Watch Columns",
    ),
    cmd(
      "haltd.addToTimeline",
      async (item?: VariableContext) => {
        const expr = await chooseExpression(client, item, offlineResolve);
        if (expr) await addToTimelineByHss(client, expr, timeline);
      },
      "Add to Timeline",
    ),
    cmd(
      "haltd.addSelectionToTimeline",
      async () => {
        const expr = await chooseExpression(client, undefined, offlineResolve);
        if (expr) await addToTimelineByHss(client, expr, timeline);
      },
      "Add Selection to Timeline",
    ),
    cmd("haltd.loadTimelinePreset", () => runLoadTimelinePreset(client, timeline, report)),
    cmd("haltd.openTimeline", () => runOpenTimeline(client, timeline), "Open Timeline"),
    cmd("haltd.openRttTerminal", (ch?: number) => rttTerminal.show(ch), "Open RTT Terminal"),
    cmd(
      "haltd.openRttPanel",
      () => {
        const ws = primaryWorkspaceRoot();
        return rttPanel.show(ws ? { workspace: ws } : undefined);
      },
      "Open RTT Panel",
    ),
    cmd("haltd.openTimelineInBrowser", () => {
      const ws = primaryWorkspaceRoot();
      return vscode.env.openExternal(
        vscode.Uri.parse(
          ws ? `${channel.timelineUrl}?workspace=${encodeURIComponent(ws)}` : channel.timelineUrl,
        ),
      );
    }),
    cmd("haltd.startRecording", () => runToggleRecording(client, report)),
    cmd(
      "haltd.showStats",
      async () => {
        diagnostics.logInfo(
          `Session stats:\n${JSON.stringify(await client.call("session.stats", {}), null, 2)}`,
        );
        diagnostics.outputChannel.show(true);
      },
      "Show Statistics",
    ),
    cmd(
      "haltd.collectDiagnostics",
      () => diagnostics.openDiagnosticsReport(),
      "Collect Diagnostics",
    ),
  );
}

export function deactivate(): void {}
