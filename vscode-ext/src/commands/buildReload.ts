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
  CaptureSignal,
  PreviewRunStatus,
  RecordingItemDto,
  RecordingStateNotification,
  SeriesInfo,
  TimelinePreset,
  TimelinePresetFile,
} from "../shared/protocol";
import {
  appendPreviewSignals,
  applyPreviewPlan,
  clearPreviewPlan,
  startPreviewRun,
  stopPreviewRun,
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
    void vscode.window.showWarningMessage(vscode.l10n.t("Haltd: no active debug session"));
    return;
  }
  status.busy(vscode.l10n.t("Building"));
  if (!(await runBuildTask(session.configuration.preLaunchTask, diagnostics))) {
    status.connected(session);
    void diagnostics.reportError(
      new Error("build failed; the target was not changed"),
      "Build & Reload",
    );
    return;
  }
  status.busy(vscode.l10n.t("Reloading"));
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
  return vscode.window.showInputBox({
    prompt: vscode.l10n.t("Expression, e.g. g_state.items[2].gain"),
  });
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
    // Mirror offline signals into the daemon sampler so Timeline shows the full
    // left symbol legend (hide/delete/color/track) immediately before debugging.
    if (client.channel !== "preview")
      await client.call("timeline.applyBatch", {
        replace: false,
        signals: exprs.map((expr) => ({ kind: "expr", expr, mode: "hss" })),
      });
    if (res.added.length === 0) {
      void vscode.window.showInformationMessage(
        vscode.l10n.t(
          "Haltd: {0} is already queued in Timeline preset '{1}'",
          expression,
          res.presetName,
        ),
      );
    } else {
      void vscode.window.showInformationMessage(
        vscode.l10n.t(
          "Haltd: Queued {0} signal(s) in Timeline preset '{1}' — they will load automatically when debugging starts",
          String(res.added.length),
          res.presetName,
        ),
      );
    }
    await timeline.show({ ...(workspace ? { workspace } : {}), reload: "1" });
    return;
  }

  if (client.channel === "preview") {
    const ws = primaryWorkspaceRoot();
    const workspace: Record<string, string> = ws ? { workspace: ws } : {};
    const { exprs } = await appendPreviewSignals(client, [expression]);
    await client.call("timeline.presets.appendSignals", { ...workspace, exprs });
    await timeline.show({ ...workspace, reload: "1" });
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
      vscode.l10n.t(
        "Haltd: {0} of {1} values did not fit in HSS and were not added",
        String(failed.length),
        String(series.length),
      ),
    );
  }
  const workspace = primaryWorkspaceRoot();
  await timeline.show({ ...(workspace ? { workspace } : {}), reload: "1" });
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

export async function autoApplyActivePresetOnBind(
  client: DataClient,
  diagnostics: DiagnosticsManager,
): Promise<void> {
  if (client.channel === "preview") {
    const run = await client
      .call<PreviewRunStatus>("preview.run.status")
      .catch(() => ({ active: false, runId: null, dir: null, summary: null }));
    if (run.active) {
      return;
    }
  }
  const listReply = await client.call<{ series: SeriesInfo[] }>("timeline.list");
  if ((listReply.series ?? []).some((s) => s.actualMode !== "rtt")) {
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
  if (client.channel === "preview") {
    // Brokered live preview only: never starts a disk Run or acquires probe keepalive.
    const ramSignals = targetPreset.signals.filter((s) => s.kind !== "rtt" && s.mode !== "rtt");
    if (ramSignals.length === 0) {
      return;
    }
    const rateHz = targetPreset.rateHz && targetPreset.rateHz > 0 ? targetPreset.rateHz : 1000;
    await applyPreviewPlan(client, ramSignals, rateHz);
  } else {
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
  }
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
        {
          placeHolder: vscode.l10n.t("Select MCU to fetch/refresh official CMSIS-SVD"),
          matchOnDescription: true,
        },
      );
      if (!picked) {
        return;
      }
      device = picked.entry.name;
    }
    const svdPath = await vscode.window.withProgress(
      {
        location: vscode.ProgressLocation.Notification,
        title: vscode.l10n.t("Haltd: Fetching official CMSIS-SVD for {0}...", device),
      },
      () => svdCache.ensureForDevice(device!, { forceRefresh: true }),
    );
    if (!svdPath) {
      void vscode.window.showWarningMessage(
        vscode.l10n.t("Haltd: could not fetch an official CMSIS-SVD file for {0}", device),
      );
      return;
    }
    const active = vscode.debug.activeDebugSession;
    if (active && active.type === DEBUG_TYPE) {
      await active.customRequest("haltd/reloadSvd", { path: svdPath });
      peripherals.refresh();
    }
    void vscode.window.showInformationMessage(vscode.l10n.t("Haltd: cached SVD at {0}", svdPath));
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
        vscode.l10n.t("Haltd: no saved Timeline presets in this workspace yet"),
      );
      return;
    }
    const picked = await vscode.window.showQuickPick(
      presets.map((p) => ({
        label: p.name,
        description: vscode.l10n.t(
          "{0} signals{1}",
          String(p.signals.length),
          p.rateHz ? ` · ${p.rateHz} Hz` : "",
        ),
        preset: p,
      })),
      { placeHolder: vscode.l10n.t("Select Timeline preset to load") },
    );
    if (!picked) {
      return;
    }
    if (client.channel === "preview") {
      if (isDebugSessionActive()) {
        const ramSignals = picked.preset.signals.filter(
          (s) => s.kind !== "rtt" && s.mode !== "rtt",
        );
        if (ramSignals.length > 0) {
          const rateHz =
            picked.preset.rateHz && picked.preset.rateHz > 0 ? picked.preset.rateHz : 1000;
          await applyPreviewPlan(client, ramSignals, rateHz);
        } else {
          await clearPreviewPlan(client);
        }
      }
    } else
      await client.call("timeline.applyBatch", {
        replace: true,
        ...(picked.preset.rateHz !== undefined && picked.preset.rateHz !== null
          ? { rateHz: picked.preset.rateHz }
          : {}),
        signals: picked.preset.signals,
      });
    await client.call("timeline.presets.setActive", { ...wsParam, name: picked.preset.name });
    await timeline.show({ ...(workspace ? { workspace } : {}), reload: "1" });
  } catch (error) {
    report(error, "Load Timeline Preset");
  }
}

export async function runOpenTimeline(client: DataClient, timeline: BackendPanel): Promise<void> {
  const workspace = primaryWorkspaceRoot();
  const baseQuery = workspace ? { workspace } : undefined;
  if (client.connected && isDebugSessionActive()) {
    await timeline.show(baseQuery);
    return;
  }
  await client.ensureConnected();
  if (client.channel === "preview") return timeline.show(baseQuery);
  const list = await client
    .call<{ series?: unknown[] }>("timeline.list")
    .catch(() => ({ series: [] }));
  if ((list.series ?? []).length > 0) {
    await timeline.show({ ...(workspace ? { workspace } : {}), reload: "1" });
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
  const presetFile = await client
    .call<TimelinePresetFile>("timeline.presets.list", workspace ? { workspace } : {})
    .catch(() => ({ version: 1, activePreset: null, presets: [] }));
  const active = selectActivePreset(presetFile);
  if (active && active.signals.length > 0) {
    await client
      .call("timeline.applyBatch", {
        replace: true,
        ...(active.rateHz !== null ? { rateHz: active.rateHz } : {}),
        signals: active.signals,
      })
      .catch(() => undefined);
  }
  await timeline.show({ ...(workspace ? { workspace } : {}), reload: "1" });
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
    if (client.channel === "preview") {
      const run = await client.call<PreviewRunStatus>("preview.run.status");
      if (run.active) {
        if (!run.runId) throw new Error("No active Run ID");
        const result = await stopPreviewRun(client, run.runId);
        recordingStateAccess.set({
          ...recordingStateAccess.get(),
          ...result,
          active: false,
          lastRecordingPath: result.path,
        });
        void vscode.window.showInformationMessage(
          vscode.l10n.t("Haltd: recorded {0} samples", String(result.samples)) +
            " · " +
            result.path,
        );
      } else {
        const workspace = primaryWorkspaceRoot();
        const live = await client
          .call<{ series?: SeriesInfo[] }>("timeline.list")
          .catch(() => ({ series: [] }));
        const liveSignals: CaptureSignal[] = (live.series ?? [])
          .filter((s) => s.mode !== "rtt" && s.actualMode !== "rtt")
          .map((s) => ({ expr: s.name, mode: s.mode, group: s.group, color: s.color }));
        let signals = liveSignals;
        let rateHz = 1000;
        if (signals.length > 0) {
          const rate = await client
            .call<{ rateHz?: number }>("timeline.rate")
            .catch(() => ({ rateHz: 1000 }));
          rateHz = rate.rateHz && rate.rateHz > 0 ? rate.rateHz : 1000;
        } else {
          const file = await client.call<TimelinePresetFile>(
            "timeline.presets.list",
            workspace ? { workspace } : {},
          );
          const preset = selectActivePreset(file);
          if (!preset)
            throw new Error(vscode.l10n.t("Save a Timeline preset before starting a preview Run."));
          signals = preset.signals.filter((s) => s.kind !== "rtt" && s.mode !== "rtt");
          if (signals.length === 0) {
            throw new Error(
              vscode.l10n.t(
                "Active Timeline preset contains no RAM signals eligible for a preview Run.",
              ),
            );
          }
          rateHz = preset.rateHz && preset.rateHz > 0 ? preset.rateHz : 1000;
        }
        const started = await startPreviewRun(client, signals, rateHz, workspace);
        recordingStateAccess.set({
          ...recordingStateAccess.get(),
          active: true,
          path: started.dir,
          startedNs: null,
          samples: 0,
          dropped: 0,
        });
        void vscode.window.showInformationMessage(
          [vscode.l10n.t("Haltd: recording; run this command again to stop"), started.notes]
            .filter(Boolean)
            .join(" · "),
        );
      }
      return;
    }
    const statusReply = await client.call<RecordingStateNotification>("record.status");
    recordingStateAccess.set(statusReply);
    if (statusReply.active) {
      const result = await client.call<{ path: string; samples: number }>("record.stop");
      recordingStateAccess.set({ ...statusReply, active: false, lastRecordingPath: result.path });
      const exportCsvBtn = vscode.l10n.t("Export CSV...");
      const revealBtn = vscode.l10n.t("Reveal in Folder");
      const openFileBtn = vscode.l10n.t("Open File");
      const choice = await vscode.window.showInformationMessage(
        vscode.l10n.t("Haltd: recorded {0} samples", String(result.samples)),
        exportCsvBtn,
        revealBtn,
      );
      if (choice === exportCsvBtn) {
        const folder = vscode.workspace.workspaceFolders?.[0]?.uri.fsPath ?? os.homedir();
        const dest = await vscode.window.showSaveDialog({
          defaultUri: vscode.Uri.file(path.join(folder, `haltd-recording-${Date.now()}.csv`)),
          filters: { [vscode.l10n.t("CSV Files")]: ["csv"] },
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
            vscode.l10n.t(
              "Haltd: exported {0} rows to {1}",
              String(exported.rows),
              path.basename(dest.fsPath),
            ),
            openFileBtn,
          );
          if (openChoice === openFileBtn) {
            const doc = await vscode.workspace.openTextDocument(dest);
            await vscode.window.showTextDocument(doc, { preview: false });
          }
        }
      } else if (choice === revealBtn) {
        await vscode.commands.executeCommand("revealFileInOS", vscode.Uri.file(result.path));
      }
    } else {
      const started = await client.call<{ path: string }>("record.start");
      recordingStateAccess.set({ ...statusReply, active: true, path: started.path });
      void vscode.window.showInformationMessage(
        vscode.l10n.t("Haltd: recording; run this command again to stop"),
      );
    }
  } catch (error) {
    report(error, "Recording");
  }
}
