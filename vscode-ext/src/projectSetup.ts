import * as fs from "fs";
import * as path from "path";
import * as vscode from "vscode";
import type { DataClient } from "./dataClient";
import { type DeviceCatalog, type DeviceEntry, formatKiB, profileOfEntry } from "./deviceAssist";
import { patchWorkspaceProject } from "./projectConfigClient";
import { resolveTaskBuildCommand, toWorkspaceRelativePath } from "./projectConfigCore";
import {
  detectDeviceHints,
  deviceMatchesHints,
  inferDefaultElfRelPath,
  isArmElfHeader,
  mergeHaltdLaunchJson,
  type ProjectBuildFiles,
  resolveOrGenerateBuildTask,
} from "./projectSetupCore";
import type { SvdCacheManager } from "./svdCache";

interface FoundElf {
  absPath: string;
  relPath: string;
  sizeBytes: number;
  mtimeMs: number;
  isDebug: boolean;
}

function formatSize(bytes: number): string {
  if (bytes >= 1024 * 1024) {
    return `${(bytes / (1024 * 1024)).toFixed(2)} MiB`;
  }
  return `${Math.max(1, Math.round(bytes / 1024))} KiB`;
}

function formatAge(mtimeMs: number): string {
  const diffSec = Math.max(0, Math.round((Date.now() - mtimeMs) / 1000));
  if (diffSec < 60) return vscode.l10n.t("just now");
  if (diffSec < 3600) return vscode.l10n.t("{0}m ago", String(Math.floor(diffSec / 60)));
  if (diffSec < 86400) return vscode.l10n.t("{0}h ago", String(Math.floor(diffSec / 3600)));
  return vscode.l10n.t("{0}d ago", String(Math.floor(diffSec / 86400)));
}

function readTextIfExists(filePath: string, maxBytes = 128 * 1024): string | undefined {
  try {
    const stat = fs.statSync(filePath);
    if (!stat.isFile()) return undefined;
    if (stat.size <= maxBytes) {
      return fs.readFileSync(filePath, "utf8");
    }
    const fd = fs.openSync(filePath, "r");
    try {
      const buf = Buffer.alloc(maxBytes);
      const bytesRead = fs.readSync(fd, buf, 0, maxBytes, 0);
      return buf.subarray(0, bytesRead).toString("utf8");
    } finally {
      fs.closeSync(fd);
    }
  } catch {
    return undefined;
  }
}

export async function pickWorkspaceFolder(): Promise<vscode.WorkspaceFolder | undefined> {
  const folders = vscode.workspace.workspaceFolders;
  if (!folders || folders.length === 0) {
    void vscode.window.showWarningMessage(
      vscode.l10n.t("Haltd: open a project folder before configuring debugging"),
    );
    return undefined;
  }
  if (folders.length === 1) {
    return folders[0];
  }
  return vscode.window.showWorkspaceFolderPick({
    placeHolder: vscode.l10n.t("Select workspace folder to configure for Haltd"),
  });
}

async function collectHintFiles(
  folder: vscode.WorkspaceFolder,
): Promise<Array<{ name: string; content: string }>> {
  const out: Array<{ name: string; content: string }> = [];
  const root = folder.uri.fsPath;
  for (const name of ["CMakeLists.txt", "Makefile", ".vscode/launch.json"]) {
    const content = readTextIfExists(path.join(root, name));
    if (content) {
      out.push({ name, content });
    }
  }
  const extraUris = await vscode.workspace.findFiles(
    new vscode.RelativePattern(
      folder,
      "{*.ioc,*.jdebug,*_FLASH.ld,*_flash.ld,cmake/*.cmake,Core/**/startup_*.s,startup_*.s}",
    ),
    "**/{.git,node_modules,build,dist,.cache}/**",
    16,
  );
  for (const uri of extraUris) {
    const content = readTextIfExists(uri.fsPath);
    if (content !== undefined) {
      out.push({ name: path.basename(uri.fsPath), content });
    } else {
      out.push({ name: path.basename(uri.fsPath), content: "" });
    }
  }
  return out;
}

async function pickTargetDevice(
  folder: vscode.WorkspaceFolder,
  catalog: DeviceCatalog,
): Promise<DeviceEntry | undefined> {
  const devices = await catalog.list();
  if (devices.length === 0) {
    throw new Error("device list is unavailable");
  }
  const hints = detectDeviceHints(await collectHintFiles(folder));

  const ranked = [...devices].sort((a, b) => {
    const ma = deviceMatchesHints(a.name, hints);
    const mb = deviceMatchesHints(b.name, hints);
    const rankA =
      ma === "exact" ? 0 : ma === "prefix" ? 1 : a.name.toUpperCase().startsWith("STM32") ? 2 : 3;
    const rankB =
      mb === "exact" ? 0 : mb === "prefix" ? 1 : b.name.toUpperCase().startsWith("STM32") ? 2 : 3;
    return rankA - rankB || a.name.localeCompare(b.name);
  });

  const items = ranked.map((entry) => {
    const match = deviceMatchesHints(entry.name, hints);
    const profile = profileOfEntry(entry);
    const hintPrefix = match ? vscode.l10n.t("$(sparkle) Detected in project · ") : "";
    return {
      label: entry.name,
      description: `${entry.core} · ${formatKiB(entry.flashSize)} Flash · ${formatKiB(entry.ramSize)} RAM`,
      detail: `${hintPrefix}${profile ? vscode.l10n.t("Profile: devices/{0}.yaml", profile) : entry.manufacturer || vscode.l10n.t("Generic")}`,
      entry,
    };
  });

  const picked = await vscode.window.showQuickPick(items, {
    placeHolder: vscode.l10n.t(
      "Step 1/2: Select target MCU (e.g. STM32H723VG, STM32G474RE, STM32F103C8)",
    ),
    matchOnDescription: true,
    matchOnDetail: true,
  });
  return picked?.entry;
}

function readArmElfInfo(root: string, absPath: string): FoundElf | undefined {
  try {
    const stat = fs.statSync(absPath);
    if (!stat.isFile() || stat.size < 64) {
      return undefined;
    }
    const fd = fs.openSync(absPath, "r");
    try {
      const header = Buffer.alloc(20);
      const read = fs.readSync(fd, header, 0, 20, 0);
      if (read < 20 || !isArmElfHeader(header)) {
        return undefined;
      }
    } finally {
      fs.closeSync(fd);
    }
    const relPath = path.relative(root, absPath).replace(/\\/g, "/");
    return {
      absPath,
      relPath,
      sizeBytes: stat.size,
      mtimeMs: stat.mtimeMs,
      isDebug: /(^|\/)debug(\/|$)/i.test(relPath),
    };
  } catch {
    return undefined;
  }
}

function readProjectBuildFiles(
  root: string,
  hints: Array<{ name: string; content: string }>,
): ProjectBuildFiles {
  const ioc = hints.find((f) => f.name.toLowerCase().endsWith(".ioc"))?.content;
  const hasNinja =
    fs.existsSync(path.join(root, "build", "build.ninja")) ||
    fs.existsSync(path.join(root, "build", "Debug", "build.ninja"));
  return {
    cmakeLists: readTextIfExists(path.join(root, "CMakeLists.txt")),
    cmakePresets: readTextIfExists(path.join(root, "CMakePresets.json")),
    makefile: readTextIfExists(path.join(root, "Makefile")),
    ioc,
    hasNinjaBuild: hasNinja,
  };
}

async function resolveElfPath(
  folder: vscode.WorkspaceFolder,
  buildFiles: ProjectBuildFiles,
): Promise<{ elfLaunchProp: string; relPath: string } | undefined> {
  const root = folder.uri.fsPath;
  const uris = await vscode.workspace.findFiles(
    new vscode.RelativePattern(folder, "**/*.{elf,axf}"),
    "**/{.git,node_modules,.cache,.vscode,release,dist}/**",
    64,
  );

  const valid = uris
    .map((uri) => readArmElfInfo(root, uri.fsPath))
    .filter((item): item is FoundElf => Boolean(item))
    .sort((a, b) => {
      if (a.isDebug !== b.isDebug) {
        return a.isDebug ? -1 : 1;
      }
      return b.mtimeMs - a.mtimeMs || a.relPath.localeCompare(b.relPath);
    });

  if (valid.length === 1) {
    return {
      elfLaunchProp: `\${workspaceFolder}/${valid[0].relPath}`,
      relPath: valid[0].relPath,
    };
  }

  if (valid.length > 1) {
    const picked = await vscode.window.showQuickPick(
      valid.map((item) => ({
        label: item.relPath,
        description: vscode.l10n.t(
          "{0} · updated {1}",
          formatSize(item.sizeBytes),
          formatAge(item.mtimeMs),
        ),
        detail: item.isDebug ? vscode.l10n.t("Debug build output") : item.absPath,
        item,
      })),
      {
        placeHolder: vscode.l10n.t(
          "Step 2/2: Found {0} ARM ELF files — select the firmware image to debug",
          String(valid.length),
        ),
        matchOnDescription: true,
      },
    );
    if (!picked) {
      return undefined;
    }
    return {
      elfLaunchProp: `\${workspaceFolder}/${picked.item.relPath}`,
      relPath: picked.item.relPath,
    };
  }

  const inferred = inferDefaultElfRelPath(buildFiles);
  const entered = await vscode.window.showInputBox({
    title: vscode.l10n.t("Haltd: Firmware ELF Path"),
    prompt: vscode.l10n.t(
      "No compiled ARM .elf found yet. Confirm the expected build output path:",
    ),
    value: `\${workspaceFolder}/${inferred}`,
    ignoreFocusOut: true,
  });
  if (!entered || !entered.trim()) {
    return undefined;
  }
  const trimmed = entered.trim();
  const relPath = trimmed.startsWith("${workspaceFolder}/")
    ? trimmed.slice("${workspaceFolder}/".length)
    : trimmed;
  return {
    elfLaunchProp: trimmed,
    relPath,
  };
}

async function resolveBuildTask(
  folder: vscode.WorkspaceFolder,
  elfRelPath: string,
  buildFiles: ProjectBuildFiles,
): Promise<{ preLaunchTask?: string; generatedTasksLabel?: string }> {
  const vscodeDir = path.join(folder.uri.fsPath, ".vscode");
  const tasksPath = path.join(vscodeDir, "tasks.json");
  const existingTasks = readTextIfExists(tasksPath);
  const decision = resolveOrGenerateBuildTask(existingTasks, elfRelPath, buildFiles);

  if (decision.defaultLabel && !decision.generatedTask) {
    return { preLaunchTask: decision.defaultLabel };
  }
  if (decision.existingLabels.length > 1) {
    const picked = await vscode.window.showQuickPick(
      [
        ...decision.existingLabels.map((label) => ({
          label,
          description: vscode.l10n.t("Existing build task"),
          none: false,
        })),
        {
          label: vscode.l10n.t("$(circle-slash) None"),
          description: vscode.l10n.t("Do not run a preLaunchTask"),
          none: true,
        },
      ],
      { placeHolder: vscode.l10n.t("Select the preLaunchTask for Build & Debug (F5 / F6)") },
    );
    if (picked && !picked.none) {
      return { preLaunchTask: picked.label };
    }
    return {};
  }
  if (decision.generatedTask) {
    fs.mkdirSync(vscodeDir, { recursive: true });
    fs.writeFileSync(tasksPath, decision.generatedTask.tasksJsonContent, "utf8");
    return {
      preLaunchTask: decision.generatedTask.label,
      generatedTasksLabel: decision.generatedTask.label,
    };
  }
  return {};
}

function inferBuildCommandForYaml(
  workspaceRoot: string,
  taskLabel: string | undefined,
  buildFiles: ProjectBuildFiles,
): string | undefined {
  const tasksPath = path.join(workspaceRoot, ".vscode", "tasks.json");
  if (taskLabel && fs.existsSync(tasksPath)) {
    try {
      const cmd = resolveTaskBuildCommand(fs.readFileSync(tasksPath, "utf8"), taskLabel);
      if (cmd) return cmd;
    } catch {
      // Ignore tasks.json read error
    }
  }
  if (buildFiles.cmakePresets) {
    try {
      const parsed = JSON.parse(buildFiles.cmakePresets) as {
        buildPresets?: Array<{ name?: string }>;
        configurePresets?: Array<{ binaryDir?: string }>;
      };
      const preset = parsed.buildPresets?.[0]?.name;
      if (preset) return `cmake --build --preset ${preset}`;
      const binDir = parsed.configurePresets?.[0]?.binaryDir;
      if (binDir) {
        const clean = binDir.replace("${sourceDir}/", "").replace("${sourceDir}", ".");
        return `cmake --build ${clean}`;
      }
    } catch {
      // Ignore CMakePresets parse error
    }
    return "cmake --build build";
  }
  if (buildFiles.cmakeLists) return "cmake --build build";
  if (buildFiles.makefile) return "make -j";
  return undefined;
}

async function writeOfficialHaltdProject(
  workspaceRoot: string,
  device: string,
  elfRelOrRaw: string,
  preLaunchTask: string | undefined,
  buildFiles: ProjectBuildFiles,
  getAdapterPath: () => string,
  client?: DataClient,
): Promise<string> {
  const relElf = toWorkspaceRelativePath(workspaceRoot, elfRelOrRaw);
  const buildCommand = inferBuildCommandForYaml(workspaceRoot, preLaunchTask, buildFiles);
  const res = await patchWorkspaceProject(
    workspaceRoot,
    {
      project: {
        device,
        elf: relElf,
        interface: "SWD",
        speed: 4000,
        flash: "changed",
        runToMain: true,
        buildCommand,
        overwriteExisting: true,
      },
    },
    client,
    getAdapterPath,
  );
  return res.projectYaml ?? path.join(workspaceRoot, ".haltd", "project.yaml");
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
  if (!folder) {
    return false;
  }

  const device = await pickTargetDevice(folder, catalog);
  if (!device) {
    return false;
  }

  const hintFiles = await collectHintFiles(folder);
  const buildFiles = readProjectBuildFiles(folder.uri.fsPath, hintFiles);
  const elfChoice = await resolveElfPath(folder, buildFiles);
  if (!elfChoice) {
    return false;
  }

  const { preLaunchTask, generatedTasksLabel } = await resolveBuildTask(
    folder,
    elfChoice.relPath,
    buildFiles,
  );

  const projectPath = await writeOfficialHaltdProject(
    folder.uri.fsPath,
    device.name,
    elfChoice.relPath,
    preLaunchTask,
    buildFiles,
    getAdapterPath,
    client,
  );

  const vscodeDir = path.join(folder.uri.fsPath, ".vscode");
  const launchPath = path.join(vscodeDir, "launch.json");
  const existingLaunch = readTextIfExists(launchPath);
  const updatedLaunch = mergeHaltdLaunchJson(existingLaunch, { preLaunchTask });

  fs.mkdirSync(vscodeDir, { recursive: true });
  fs.writeFileSync(launchPath, updatedLaunch, "utf8");

  if (svdCache.autoDownloadEnabled()) {
    void svdCache
      .ensureForDevice(device.name, { manufacturer: device.manufacturer })
      .then((svdPath) => {
        if (svdPath) {
          log(`SVD ready for ${device.name}: ${svdPath}`);
        }
      });
  }

  const projectDoc = await vscode.workspace.openTextDocument(vscode.Uri.file(projectPath));
  await vscode.window.showTextDocument(projectDoc, { preview: false });

  const taskNote = generatedTasksLabel
    ? vscode.l10n.t(' · generated task "{0}"', generatedTasksLabel)
    : preLaunchTask
      ? vscode.l10n.t(' · task "{0}"', preLaunchTask)
      : "";
  const startDebugBtn = vscode.l10n.t("Start Debugging (F5)");
  const selectProbeBtn = vscode.l10n.t("Select Debug Probe");
  const choice = await vscode.window.showInformationMessage(
    vscode.l10n.t(
      "Haltd: configured {0} ({1}{2}) in .haltd/project.yaml",
      device.name,
      elfChoice.relPath,
      taskNote,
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

/**
 * Used by `DebugConfigurationProvider.provideDebugConfigurations` when VS Code asks
 * to populate a new `launch.json`.
 */
export async function provideWizardConfigurations(
  folder: vscode.WorkspaceFolder | undefined,
  catalog: DeviceCatalog,
  svdCache: SvdCacheManager,
  log: (msg: string) => void,
  getAdapterPath: () => string,
  client?: DataClient,
): Promise<vscode.DebugConfiguration[]> {
  if (folder) {
    const device = await pickTargetDevice(folder, catalog);
    if (device) {
      const hintFiles = await collectHintFiles(folder);
      const buildFiles = readProjectBuildFiles(folder.uri.fsPath, hintFiles);
      const elfChoice = await resolveElfPath(folder, buildFiles);
      if (elfChoice) {
        const { preLaunchTask } = await resolveBuildTask(folder, elfChoice.relPath, buildFiles);
        await writeOfficialHaltdProject(
          folder.uri.fsPath,
          device.name,
          elfChoice.relPath,
          preLaunchTask,
          buildFiles,
          getAdapterPath,
          client,
        );
        if (svdCache.autoDownloadEnabled()) {
          void svdCache
            .ensureForDevice(device.name, { manufacturer: device.manufacturer })
            .then((svdPath) => {
              if (svdPath) log(`SVD ready for ${device.name}: ${svdPath}`);
            });
        }
        return [
          {
            name: "Haltd: Build & Debug",
            type: "haltd",
            request: "launch",
            ...(preLaunchTask ? { preLaunchTask } : {}),
          },
          {
            name: "Haltd: Attach",
            type: "haltd",
            request: "attach",
          },
        ];
      }
    }
  }
  return [
    {
      name: "Haltd: Build & Debug",
      type: "haltd",
      request: "launch",
    },
    {
      name: "Haltd: Attach",
      type: "haltd",
      request: "attach",
    },
  ];
}
