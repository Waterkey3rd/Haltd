import * as fs from "fs";
import * as path from "path";
import * as vscode from "vscode";

const WELCOME_STATE_KEY = "haltd.welcomeShown.v1";
const DEFAULT_EXTENSION_ID = "WaterKeyqwq.haltd-embedded";

export function isWorkspaceConfigured(): boolean {
  const folders = vscode.workspace.workspaceFolders ?? [];
  return folders.some((folder) =>
    fs.existsSync(path.join(folder.uri.fsPath, ".haltd", "project.yaml")),
  );
}

export async function refreshProjectConfiguredContext(): Promise<boolean> {
  const configured = isWorkspaceConfigured();
  await vscode.commands.executeCommand("setContext", "haltd.projectConfigured", configured);
  return configured;
}

export function maybePromptFirstRunWalkthrough(
  context: vscode.ExtensionContext,
  configured: boolean,
  extensionId: string = DEFAULT_EXTENSION_ID,
): void {
  if (configured || (vscode.workspace.workspaceFolders?.length ?? 0) === 0) {
    return;
  }
  if (context.globalState.get<boolean>(WELCOME_STATE_KEY)) {
    return;
  }
  void context.globalState.update(WELCOME_STATE_KEY, true);
  const openQuickStart = vscode.l10n.t("Open Quick Start");
  const configureProject = vscode.l10n.t("Configure Project");
  const dismiss = vscode.l10n.t("Don't Show Again");
  void vscode.window
    .showInformationMessage(
      vscode.l10n.t(
        "Haltd: Welcome! Configure this workspace or open Quick Start to set up your probe and project.",
      ),
      openQuickStart,
      configureProject,
      dismiss,
    )
    .then((choice) => {
      if (choice === openQuickStart) {
        void vscode.commands.executeCommand(
          "workbench.action.openWalkthrough",
          `${extensionId}#haltd.getStarted`,
          false,
        );
      } else if (choice === configureProject) {
        void vscode.commands.executeCommand("haltd.configureProject");
      }
    });
}
