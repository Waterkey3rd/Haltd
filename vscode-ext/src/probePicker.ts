import { execFile } from "node:child_process";
import { promisify } from "node:util";
import * as vscode from "vscode";
import type { DataClient } from "./dataClient";
import {
  endpointError,
  launchOverrides,
  type ProbeList,
  planProbeEdit,
  probeChoices,
  type Selection,
} from "./probePickerCore";
import { pickWorkspaceFolder } from "./projectSetup";

export async function fetchProbeInventory(
  client: DataClient,
  executable: string,
  lan: boolean,
): Promise<ProbeList> {
  if (client.connected) {
    return client.call<ProbeList>("probe.list", lan ? { includeLan: true } : {});
  }
  const args = ["probe", "list", "--json"];
  if (lan) args.push("--lan");
  const { stdout, stderr } = await promisify(execFile)(executable, args, { timeout: 8000 });
  const probes = JSON.parse(stdout);
  if (!Array.isArray(probes)) throw new Error("Invalid probe list from haltd");
  return { probes, warnings: stderr.split(/\r?\n/).filter((line) => line.startsWith("warning:")) };
}

export async function selectProbe(
  client: DataClient,
  executable: string,
  target?: vscode.WorkspaceFolder,
): Promise<void> {
  const folder = target ?? (await pickWorkspaceFolder());
  if (!folder) return;
  let list = await fetchProbeInventory(client, executable, false);
  let selected: Selection;
  for (;;) {
    const choice = await vscode.window.showQuickPick(probeChoices(list.probes), {
      title: `Haltd: Select Debug Probe · ${folder.name}`,
      placeHolder: "Choose a probe for the next debug session",
      matchOnDescription: true,
      matchOnDetail: true,
    });
    if (!choice) return;
    if (choice.action === "scan") {
      list = await vscode.window.withProgress(
        {
          location: vscode.ProgressLocation.Notification,
          title: "Haltd: Scanning LAN for XR-DAP…",
        },
        () => fetchProbeInventory(client, executable, true),
      );
      if (list.warnings?.length) void vscode.window.showWarningMessage(list.warnings.join("\n"));
      else if (!list.probes.some((p) => p.transport === "tcp")) {
        void vscode.window.showInformationMessage(
          "No XR-DAP LAN advertisements found. Try entering a TCP address manually.",
        );
      }
      continue;
    }
    if (choice.action === "manual") {
      const input = await vscode.window.showInputBox({
        title: "XR-DAP endpoint",
        placeHolder: "tcp:probe.local:3241 or mdns:XRobot-XRDAP-…",
        validateInput: endpointError,
      });
      if (!input) return;
      selected = { kind: "xrdap", selector: input.trim() };
      break;
    }
    if (!choice.selection) {
      void vscode.window.showWarningMessage(choice.detail || "Probe unavailable");
      continue;
    }
    selected = choice.selection;
    break;
  }

  const edit = planProbeEdit(folder.uri.fsPath, selected);
  const configs = vscode.workspace
    .getConfiguration("launch", folder.uri)
    .get<Record<string, unknown>[]>("configurations", []);
  const overrides = launchOverrides(configs, selected);
  const detail = [
    "Only .haltd/local.yaml will change. Existing sessions stay connected.",
    edit.clearDll ? "Clears the local J-Link DLL override for this selection." : "",
    overrides.length ? `launch.json overrides take priority:\n${overrides.join("\n")}` : "",
  ]
    .filter(Boolean)
    .join("\n");
  const label = `${selected.kind} · ${selected.selector || "local USB"}`;
  const confirm = await vscode.window.showInformationMessage(
    `Use ${label} in ${folder.name}?`,
    { modal: true, detail },
    "Save Probe",
  );
  if (confirm !== "Save Probe") return;
  if (vscode.workspace.textDocuments.some((d) => d.isDirty && d.uri.fsPath === edit.file)) {
    throw new Error("Save local.yaml in the editor before selecting a probe");
  }
  edit.save();
  void vscode.window.showInformationMessage(`Haltd: saved ${label} for ${folder.name}`);
}
