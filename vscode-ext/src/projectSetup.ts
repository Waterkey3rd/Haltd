import * as fs from "fs";
import * as path from "path";
import * as vscode from "vscode";
import type { DataClient } from "./dataClient";
import { type DeviceCatalog, type DeviceEntry, pickDeviceFromCatalog } from "./deviceAssist";
import { discoverWorkspaceProject, patchWorkspaceProject } from "./projectConfigClient";
import { mergeHaltdLaunchJson, toWorkspaceRelativePath } from "./projectConfigCore";
import type { ProjectSummary } from "./shared/protocol";
import type { SvdCacheManager } from "./svdCache";

export async function pickWorkspaceFolder(): Promise<vscode.WorkspaceFolder | undefined> {
  const folders = vscode.workspace.workspaceFolders;
  if (!folders || folders.length === 0) {
    void vscode.window.showWarningMessage(
      vscode.l10n.t("Haltd: open a project folder before configuring debugging"),
    );
    return undefined;
  }
  return folders.length === 1
    ? folders[0]
    : vscode.window.showWorkspaceFolderPick({
        placeHolder: vscode.l10n.t("Select workspace folder to configure for Haltd"),
      });
}

async function pickElfRelPath(
  root: string,
  summary: ProjectSummary | null,
): Promise<string | undefined> {
  const elfs = summary?.discoveredElfs ?? [];
  if (elfs.length === 1) return toWorkspaceRelativePath(root, elfs[0].path);
  if (elfs.length > 1) {
    const picked = await vscode.window.showQuickPick(
      elfs.map((e) => ({
        label: e.relPath || toWorkspaceRelativePath(root, e.path),
        description: `${Math.max(1, Math.round(e.size / 1024))} KiB`,
        detail: e.path,
      })),
      {
        placeHolder: vscode.l10n.t(
          "Step 2/2: Found {0} ARM ELF files — select the firmware image to debug",
          String(elfs.length),
        ),
        matchOnDescription: true,
      },
    );
    return picked?.label;
  }
  const fallback = summary?.elf ? toWorkspaceRelativePath(root, summary.elf) : "build/firmware.elf";
  const entered = await vscode.window.showInputBox({
    title: vscode.l10n.t("Haltd: Firmware ELF Path"),
    prompt: vscode.l10n.t(
      "No compiled ARM .elf found yet. Confirm the expected build output path:",
    ),
    value: `\${workspaceFolder}/${fallback}`,
    ignoreFocusOut: true,
  });
  return entered?.trim() ? toWorkspaceRelativePath(root, entered) : undefined;
}

async function configureWorkspace(
  folder: vscode.WorkspaceFolder,
  catalog: DeviceCatalog,
  svdCache: SvdCacheManager,
  log: (msg: string) => void,
  getAdapterPath: () => string,
  client?: DataClient,
): Promise<{ device: DeviceEntry; relElf: string; projectYaml: string } | undefined> {
  const root = folder.uri.fsPath;
  const summary = await discoverWorkspaceProject(root, client, getAdapterPath);
  const device = await pickDeviceFromCatalog(catalog, {
    placeHolder: vscode.l10n.t(
      "Step 1/2: Select target MCU (e.g. STM32H723VG, STM32G474RE, STM32F103C8)",
    ),
    detectedDevice: summary?.device,
  });
  if (!device) return undefined;
  const relElf = await pickElfRelPath(root, summary);
  if (!relElf) return undefined;
  const res = await patchWorkspaceProject(
    root,
    {
      project: {
        device: device.name,
        elf: relElf,
        interface: "SWD",
        speed: 4000,
        flash: "changed",
        runToMain: true,
        ...(summary?.buildCommand ? { buildCommand: summary.buildCommand } : {}),
        overwriteExisting: true,
      },
    },
    client,
    getAdapterPath,
  );
  if (svdCache.autoDownloadEnabled()) {
    void svdCache.ensureForDevice(device.name, { manufacturer: device.manufacturer }).then((p) => {
      if (p) log(`SVD ready for ${device.name}: ${p}`);
    });
  }
  return {
    device,
    relElf,
    projectYaml: res.projectYaml ?? path.join(root, ".haltd", "project.yaml"),
  };
}

export async function runConfigureProject(
  catalog: DeviceCatalog,
  svdCache: SvdCacheManager,
  log: (msg: string) => void,
  getAdapterPath: () => string,
  client?: DataClient,
  targetFolder?: vscode.WorkspaceFolder,
): Promise<boolean> {
  const folder = targetFolder ?? (await pickWorkspaceFolder());
  if (!folder) return false;
  const result = await configureWorkspace(folder, catalog, svdCache, log, getAdapterPath, client);
  if (!result) return false;

  const vscodeDir = path.join(folder.uri.fsPath, ".vscode");
  const launchPath = path.join(vscodeDir, "launch.json");
  const existingLaunch = fs.existsSync(launchPath)
    ? fs.readFileSync(launchPath, "utf8")
    : undefined;
  fs.mkdirSync(vscodeDir, { recursive: true });
  fs.writeFileSync(launchPath, mergeHaltdLaunchJson(existingLaunch), "utf8");

  const doc = await vscode.workspace.openTextDocument(vscode.Uri.file(result.projectYaml));
  await vscode.window.showTextDocument(doc, { preview: false });

  const startDebugBtn = vscode.l10n.t("Start Debugging (F5)");
  const selectProbeBtn = vscode.l10n.t("Select Debug Probe");
  const choice = await vscode.window.showInformationMessage(
    vscode.l10n.t(
      "Haltd: configured {0} ({1}{2}) in .haltd/project.yaml",
      result.device.name,
      result.relElf,
      "",
    ),
    startDebugBtn,
    selectProbeBtn,
  );
  if (choice === selectProbeBtn) {
    await vscode.commands.executeCommand("haltd.selectProbe", folder);
  } else if (choice === startDebugBtn) {
    await vscode.debug.startDebugging(folder, "Haltd: Build & Debug");
  }
  return true;
}

export async function provideWizardConfigurations(
  folder: vscode.WorkspaceFolder | undefined,
  catalog: DeviceCatalog,
  svdCache: SvdCacheManager,
  log: (msg: string) => void,
  getAdapterPath: () => string,
  client?: DataClient,
): Promise<vscode.DebugConfiguration[]> {
  if (folder) {
    await configureWorkspace(folder, catalog, svdCache, log, getAdapterPath, client);
  }
  return [
    { name: "Haltd: Build & Debug", type: "haltd", request: "launch" },
    { name: "Haltd: Attach", type: "haltd", request: "attach" },
  ];
}
