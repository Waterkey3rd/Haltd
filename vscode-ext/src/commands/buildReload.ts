import * as vscode from "vscode";
import type { BackendPanel } from "../backendPanel";
import type { DataClient } from "../dataClient";
import { DEBUG_TYPE, isDebugSessionActive, primaryWorkspaceRoot } from "../debugSession";
import type { PeripheralsView } from "../debugViews";
import type { DeviceCatalog } from "../deviceAssist";
import type { DiagnosticsManager } from "../errors";
import { type ResolveReply, resolveEditorExpression } from "../exprExtract";
import { inspectOfflineSymbol } from "../projectConfigClient";
import {
  type AppendSignalsReply,
  appendSignals,
  applyPlan,
  applyRttPlots,
  clearPlan,
  type RunStatus,
  ramCaptureSignals,
  type SeriesInfo,
  splitPresetSignals,
  startRun,
  stopRun,
  type TimelinePreset,
  type TimelinePresetFile,
} from "../shared/protocol";
import type { StatusBar } from "../statusBar";
import type { SvdCacheManager } from "../svdCache";
import type { VariableContext } from "../watchTakeover";

export async function runBuildTask(
  name: string | undefined,
  diagnostics: DiagnosticsManager,
): Promise<boolean> {
  if (!name) return true;
  const task = (await vscode.tasks.fetchTasks()).find((t) => t.name === name);
  if (!task) {
    void diagnostics.reportError(new Error(`build task "${name}" was not found`), "Build & Reload");
    return false;
  }
  const exec = await vscode.tasks.executeTask(task);
  return new Promise<boolean>((resolve) => {
    const sub = vscode.tasks.onDidEndTaskProcess((e) => {
      if (e.execution === exec) {
        sub.dispose();
        resolve(e.exitCode === 0);
      }
    });
  });
}

async function applyPreviewPreset(client: DataClient, preset: TimelinePreset) {
  const { ram, rtt } = splitPresetSignals(preset.signals);
  if (ram.length) await applyPlan(client, ram, preset.rateHz || 1000);
  else await clearPlan(client);
  await applyRttPlots(client, rtt, true);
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

export async function chooseExpression(
  client: DataClient,
  context?: VariableContext,
  offlineResolve?: (candidates: string[]) => Promise<ResolveReply | undefined>,
): Promise<string | undefined> {
  const fromVar = context?.variable?.evaluateName ?? context?.variable?.name;
  if (fromVar) return fromVar;
  const editor = vscode.window.activeTextEditor;
  if (editor) {
    const resolved = await resolveEditorExpression(editor, client, offlineResolve);
    if (resolved) return resolved;
  }
  return vscode.window.showInputBox({
    prompt: vscode.l10n.t("Expression, e.g. g_state.items[2].gain"),
  });
}

export async function addToTimelineByHss(
  client: DataClient,
  expression: string,
  timeline: BackendPanel,
): Promise<void> {
  const ws = primaryWorkspaceRoot();
  const wsParam: Record<string, string> = ws ? { workspace: ws } : {};
  if (!client.connected || !isDebugSessionActive()) {
    const inspected = await inspectOfflineSymbol(client, ws, expression, 2);
    if (inspected.node.derefRequiresTarget) {
      throw new Error(`${expression}: requires a live target to dereference pointers`);
    }
    const exprs = inspected.leaves.length
      ? inspected.leaves.map((l) => l.expr)
      : inspected.node.plottable
        ? [inspected.node.expr]
        : [];
    if (!exprs.length)
      throw new Error(`${expression} has no plottable scalar fields to add to Timeline`);
    const res = await client.call<AppendSignalsReply>("timeline.presets.appendSignals", {
      ...wsParam,
      exprs,
    });
    void vscode.window.showInformationMessage(
      res.added.length === 0
        ? vscode.l10n.t(
            "Haltd: {0} is already queued in Timeline preset '{1}'",
            expression,
            res.presetName,
          )
        : vscode.l10n.t(
            "Haltd: Queued {0} signal(s) in Timeline preset '{1}' — they will load automatically when debugging starts",
            String(res.added.length),
            res.presetName,
          ),
    );
    await timeline.show({ ...wsParam, reload: "1" });
    return;
  }
  const { exprs } = await appendSignals(client, [expression]);
  await client.call("timeline.presets.appendSignals", { ...wsParam, exprs });
  await timeline.show({ ...wsParam, reload: "1" });
}

export async function autoApplyActivePresetOnBind(
  client: DataClient,
  diagnostics: DiagnosticsManager,
): Promise<void> {
  if ((await client.call<RunStatus>("run.status")).active) return;
  const listReply = await client.call<{ series: SeriesInfo[] }>("timeline.list");
  if ((listReply.series ?? []).some((s) => s.actualMode !== "rtt")) return;
  const ws = primaryWorkspaceRoot();
  const file = await client.call<TimelinePresetFile>(
    "timeline.presets.list",
    ws ? { workspace: ws } : {},
  );
  const preset = file.activePreset
    ? file.presets.find((p) => p.name === file.activePreset)
    : undefined;
  if (!preset?.signals.length) return;
  await applyPreviewPreset(client, preset);
  diagnostics.logInfo(
    `Auto-applied Timeline preset '${preset.name}' (${preset.signals.length} signal(s))`,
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
      const picked = await vscode.window.showQuickPick(
        (await catalog.list()).map((d) => ({ label: d.name, description: d.core, entry: d })),
        {
          placeHolder: vscode.l10n.t("Select MCU to fetch/refresh official CMSIS-SVD"),
          matchOnDescription: true,
        },
      );
      if (!picked) return;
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
    if (active?.type === DEBUG_TYPE) {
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
    const ws = primaryWorkspaceRoot();
    const wsParam = ws ? { workspace: ws } : {};
    const presets =
      (await client.call<TimelinePresetFile>("timeline.presets.list", wsParam)).presets ?? [];
    if (!presets.length) {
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
    if (!picked) return;
    if (isDebugSessionActive()) await applyPreviewPreset(client, picked.preset);
    await client.call("timeline.presets.setActive", { ...wsParam, name: picked.preset.name });
    await timeline.show({ ...(ws ? { workspace: ws } : {}), reload: "1" });
  } catch (error) {
    report(error, "Load Timeline Preset");
  }
}

export async function runOpenTimeline(client: DataClient, timeline: BackendPanel): Promise<void> {
  const ws = primaryWorkspaceRoot();
  await client.ensureConnected();
  await timeline.show(ws ? { workspace: ws } : undefined);
}

export async function runToggleRecording(
  client: DataClient,
  report: (error: unknown, source?: string) => void,
): Promise<void> {
  try {
    await client.ensureConnected();
    const run = await client.call<RunStatus>("run.status");
    if (run.active) {
      if (!run.runId) throw new Error("No active Run ID");
      const res = await stopRun(client, run.runId);
      void vscode.window.showInformationMessage(
        `${vscode.l10n.t("Haltd: recorded {0} samples", String(res.samples))} · ${res.path}`,
      );
      return;
    }
    const ws = primaryWorkspaceRoot();
    const live = await client
      .call<{ series?: SeriesInfo[] }>("timeline.list")
      .catch(() => ({ series: [] }));
    let signals = ramCaptureSignals(live.series);
    let rateHz = 1000;
    if (signals.length) {
      const rate = await client
        .call<{ rateHz?: number }>("timeline.rate")
        .catch(() => ({ rateHz: 1000 }));
      rateHz = rate.rateHz && rate.rateHz > 0 ? rate.rateHz : 1000;
    } else {
      const file = await client.call<TimelinePresetFile>(
        "timeline.presets.list",
        ws ? { workspace: ws } : {},
      );
      const preset =
        (file.activePreset && file.presets.find((p) => p.name === file.activePreset)) ||
        file.presets[0];
      if (preset && !live.series?.length) {
        signals = splitPresetSignals(preset.signals).ram;
        rateHz = preset.rateHz || 1000;
      }
    }
    const started = await startRun(client, signals, rateHz, ws);
    void vscode.window.showInformationMessage(
      [vscode.l10n.t("Haltd: recording; run this command again to stop"), started.notes]
        .filter(Boolean)
        .join(" · "),
    );
  } catch (error) {
    report(error, "Recording");
  }
}
