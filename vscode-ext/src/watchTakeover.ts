import * as vscode from "vscode";

const BUILT_IN_WATCH_VIEW = "workbench.debug.watchExpressionsView";
const BUILT_IN_ADD_TO_WATCH = [
  "debug.addToWatchExpressions",
  "editor.debug.action.selectionToWatch",
];

export interface VariableContext {
  variable?: { evaluateName?: string; name?: string };
}

/** While a Haltd session runs, the built-in Add to Watch commands feed Live
 *  Watch instead. A later command registration takes precedence over the
 *  built-in one, and disposing it restores the original for other debuggers. */
export class WatchTakeover implements vscode.Disposable {
  private active: vscode.Disposable[] = [];

  constructor(private readonly add: (context?: VariableContext) => Promise<void>) {}

  start(): void {
    if (this.active.length === 0) {
      this.active = BUILT_IN_ADD_TO_WATCH.map((id) =>
        vscode.commands.registerCommand(id, (context?: VariableContext) => this.add(context)),
      );
    }
  }

  dispose(): void {
    this.active.forEach((item) => item.dispose());
    this.active = [];
  }
}

export function replacesWatchView(): boolean {
  return vscode.workspace.getConfiguration("haltd").get<boolean>("replaceWatchView", true);
}

/** Hides the built-in Watch view. Only works while the Run and Debug view is
 *  open, so it is tried again when execution first stops. */
export function hideBuiltInWatch(): void {
  if (replacesWatchView()) {
    vscode.commands
      .executeCommand(`${BUILT_IN_WATCH_VIEW}.removeView`)
      .then(undefined, () => undefined);
  }
}
