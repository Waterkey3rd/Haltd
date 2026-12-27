import { execFile } from "node:child_process";
import { promisify } from "node:util";
import * as vscode from "vscode";
import type { DataClient } from "./dataClient";
import {
  endpointError,
  launchOverrides,
  type ProbeList,
  type ProbePickerStrings,
  probeChoices,
  type Selection,
} from "./probePickerCore";
import { selectWorkspaceProbe } from "./projectConfigClient";
import { pickWorkspaceFolder } from "./projectSetup";

function localizedProbePickerStrings(): ProbePickerStrings {
  return {
    autoLocalUsb: vscode.l10n.t("$(plug) Automatic — local USB"),
    ambiguousSerial: vscode.l10n.t("Ambiguous serial — verify the address and enter it manually"),
    permissionDenied: vscode.l10n.t("Permission denied"),
    probeBusy: vscode.l10n.t("Probe busy"),
    missingSelector: vscode.l10n.t("Missing selector"),
    scanLan: vscode.l10n.t("$(search) Scan LAN for XR-DAP…"),
    enterManually: vscode.l10n.t("$(edit) Enter XR-DAP endpoint manually…"),
    localUsb: vscode.l10n.t("local USB"),
    dllOverrideSuffix: vscode.l10n.t(" (J-Link DLL override)"),
    invalidScheme: vscode.l10n.t(
      "Use tcp:<host[:port]>, mdns:<full serial>, usb:<serial> or serial:<port>",
    ),
    invalidTcpHost: vscode.l10n.t("Expected a TCP hostname or IP and optional port 1–65535"),
    invalidMdnsSerial: vscode.l10n.t("Enter the full mDNS serial number"),
  };
}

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
  const strings = localizedProbePickerStrings();
  let list = await fetchProbeInventory(client, executable, false);
  let selected: Selection;
  for (;;) {
    const choice = await vscode.window.showQuickPick(probeChoices(list.probes, strings), {
      title: vscode.l10n.t("Haltd: Select Debug Probe · {0}", folder.name),
      placeHolder: vscode.l10n.t("Choose a probe for the next debug session"),
      matchOnDescription: true,
      matchOnDetail: true,
    });
    if (!choice) return;
    if (choice.action === "scan") {
      list = await vscode.window.withProgress(
        {
          location: vscode.ProgressLocation.Notification,
          title: vscode.l10n.t("Haltd: Scanning LAN for XR-DAP…"),
        },
        () => fetchProbeInventory(client, executable, true),
      );
      if (list.warnings?.length) void vscode.window.showWarningMessage(list.warnings.join("\n"));
      else if (!list.probes.some((p) => p.transport === "tcp")) {
        void vscode.window.showInformationMessage(
          vscode.l10n.t("No XR-DAP LAN advertisements found. Try entering a TCP address manually."),
        );
      }
      continue;
    }
    if (choice.action === "manual") {
      const input = await vscode.window.showInputBox({
        title: vscode.l10n.t("XR-DAP endpoint"),
        placeHolder: "tcp:probe.local:3241 or mdns:XRobot-XRDAP-…",
        validateInput: (val) => endpointError(val, strings),
      });
      if (!input) return;
      selected = { kind: "xrdap", selector: input.trim() };
      break;
    }
    if (!choice.selection) {
      void vscode.window.showWarningMessage(choice.detail || vscode.l10n.t("Probe unavailable"));
      continue;
    }
    selected = choice.selection;
    break;
  }

  const plan = await selectWorkspaceProbe(
    folder.uri.fsPath,
    { kind: selected.kind, selector: selected.selector, dryRun: true },
    client,
    () => executable,
  );
  const configs = vscode.workspace
    .getConfiguration("launch", folder.uri)
    .get<Record<string, unknown>[]>("configurations", []);
  const overrides = launchOverrides(configs, selected, strings);
  const detail = [
    vscode.l10n.t("Only .haltd/local.yaml will change. Existing sessions stay connected."),
    plan.clearDll ? vscode.l10n.t("Clears the local J-Link DLL override for this selection.") : "",
    overrides.length
      ? vscode.l10n.t("launch.json overrides take priority:\n{0}", overrides.join("\n"))
      : "",
  ]
    .filter(Boolean)
    .join("\n");
  const label = `${selected.kind} · ${selected.selector || strings.localUsb}`;
  const saveProbeBtn = vscode.l10n.t("Save Probe");
  const confirm = await vscode.window.showInformationMessage(
    vscode.l10n.t("Use {0} in {1}?", label, folder.name),
    { modal: true, detail },
    saveProbeBtn,
  );
  if (confirm !== saveProbeBtn) return;
  if (vscode.workspace.textDocuments.some((d) => d.isDirty && d.uri.fsPath === plan.localYaml)) {
    throw new Error(vscode.l10n.t("Save local.yaml in the editor before selecting a probe"));
  }
  await selectWorkspaceProbe(
    folder.uri.fsPath,
    {
      kind: selected.kind,
      selector: selected.selector,
      dryRun: false,
      expectedHash: plan.localHash,
    },
    client,
    () => executable,
  );
  void vscode.window.showInformationMessage(
    vscode.l10n.t("Haltd: saved {0} for {1}", label, folder.name),
  );
}
