import * as os from "os";
import * as path from "path";
import * as vscode from "vscode";
import type { BackendPanel } from "../backendPanel";
import type { DataClient } from "../dataClient";
import { DEBUG_TYPE, isDebugSessionActive, primaryWorkspaceRoot } from "../debugSession";
import type { PeripheralsView } from "../debugViews";
import type { DeviceCatalog } from "../deviceAssist";
import type { DiagnosticsManager } from "../errors";
import { type ResolveReply, resolveEditorExpression } from "../exprExtract";
import type { OfflineSymbolResolver } from "../offlineSymbols";
import type {
  AppendSignalsReply,
  RecordingItemDto,
  RecordingStateNotification,
  RemoveSignalReply,
  TimelinePreset,
  TimelinePresetFile,
} from "../shared/protocol";
import type { StatusBar } from "../statusBar";
import type { SvdCacheManager } from "../svdCache";
import type { VariableContext } from "../watchTakeover";

interface AddedSeries {
  seriesId: number;
  name: string;
  actualMode: string;
  error: string | null;
}

/** Run the session's preLaunchTask, resolving true if it succeeded. */
export async function runBuildTask(
  name: string | undefined,
  diagnostics: DiagnosticsManager,
): Promise<boolean> {
  if (!name) {
    return true;
  }
  const tasks = await vscode.tasks.fetchTasks();
  const task = tasks.find((candidate) => candidate.name === name);
  if (!task) {
    void diagnostics.reportError(new Error(`build task "${name}" was not found`), "Build & Reload");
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

export async function buildAndReload(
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

/** The expression a command applies to: a Variables entry, the editor's
 *  selection, an automatically expanded chain + namespace expression at the
 *  cursor, or else whatever the user types. */
export async function chooseExpression(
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

/** Plot an expression at the HSS rate when debugging, or validate and queue it
 *  in the daemon preset store when offline. */
export async function addToTimelineByHss(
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

  const { series } = await client.call<{ series: AddedSeries[] }>("timeline.add", {
    expr: expression,
    mode: "hss",
  });
  // "off" means set up and waiting for the Timeline's rate to be chosen.
  const failed = series.filter(
    (item) =>
      item.actualMode !== "hss" && item.actualMode !== "probe-timed" && item.actualMode !== "off",
  );
  await Promise.all(
    failed.map((item) => client.call("timeline.remove", { seriesId: item.seriesId })),
  );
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

export async function openOfflineTimelinePicker(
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

export async function autoApplyActivePresetOnBind(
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

export async function runFetchSvd(
  catalog: DeviceCatalog,
  svdCache: SvdCacheManager,
  peripherals: PeripheralsView,
  report: (error: unknown, source?: string) => void,
): Promise<void> {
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
}

export async function runLoadTimelinePreset(
  client: DataClient,
  timeline: BackendPanel,
  report: (error: unknown, source?: string) => void,
): Promise<void> {
  try {
    await client.ensureConnected();
    const workspace = primaryWorkspaceRoot();
    const wsParam = workspace ? { workspace } : {};
    const reply = await client.call<TimelinePresetFile>("timeline.presets.list", wsParam);
    const presets = reply.presets ?? [];
    if (presets.length === 0) {
      void vscode.window.showInformationMessage(
        "Haltd: no saved Timeline presets in this workspace yet",
      );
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
    await timeline.show(workspace ? { workspace } : undefined);
  } catch (error) {
    report(error, "Load Timeline Preset");
  }
}

export async function runOpenTimeline(
  client: DataClient,
  timeline: BackendPanel,
  offlineSymbols: OfflineSymbolResolver,
): Promise<void> {
  const workspace = primaryWorkspaceRoot();
  const baseQuery = workspace ? { workspace } : undefined;
  if (client.connected && isDebugSessionActive()) {
    await timeline.show(baseQuery);
    return;
  }
  await client.ensureConnected();
  const list = await client
    .call<{ series?: unknown[] }>("timeline.list")
    .catch(() => ({ series: [] }));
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
}

export async function runToggleRecording(
  client: DataClient,
  recordingStateAccess: {
    get: () => RecordingStateNotification;
    set: (next: RecordingStateNotification) => void;
  },
  report: (error: unknown, source?: string) => void,
): Promise<void> {
  try {
    await client.ensureConnected();
    const statusReply = await client.call<RecordingStateNotification>("record.status");
    recordingStateAccess.set(statusReply);
    if (statusReply.active) {
      const result = await client.call<{ path: string; samples: number }>("record.stop");
      recordingStateAccess.set({ ...statusReply, active: false, lastRecordingPath: result.path });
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
      recordingStateAccess.set({ ...statusReply, active: true, path: started.path });
      void vscode.window.showInformationMessage("Haltd: recording; run this command again to stop");
    }
  } catch (error) {
    report(error, "Recording");
  }
}
