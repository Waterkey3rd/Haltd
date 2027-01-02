/**
 * Thin VS Code host wrapper for Live Watch (`haltd.liveWatch` bottom panel +
 * `haltd.liveWatchPanel` popped-out editor tab), both backed directly by the
 * single daemon WebUI (`/?surface=watch&chrome=minimal`).
 */

import * as vscode from "vscode";
import { BackendPanel, BackendViewProvider, type HostBridgeHandler } from "./backendPanel";
import type { DataClient } from "./dataClient";
import { DEBUG_TYPE } from "./debugSession";
import { ALL_OPTIONAL_COLUMNS, type WatchColumnKey } from "./shared/liveWatchProtocol";

export class LiveWatchHost implements vscode.WebviewViewProvider, vscode.Disposable {
  private readonly view: BackendViewProvider;
  private readonly popped: BackendPanel;

  constructor(
    extensionUri: vscode.Uri,
    watchUrl: string,
    client: DataClient,
    onHostMessage: HostBridgeHandler,
    onError: (error: unknown, context: string) => void,
  ) {
    this.view = new BackendViewProvider(
      "haltd.liveWatch",
      watchUrl,
      client,
      onHostMessage,
      onError,
    );
    this.popped = new BackendPanel("Live Watch", watchUrl, client, onError, {
      viewType: "haltd.liveWatchPanel",
      iconPath: vscode.Uri.joinPath(extensionUri, "resources", "livewatch.svg"),
      onHostMessage,
    });
  }

  resolveWebviewView(webviewView: vscode.WebviewView): void {
    this.view.resolveWebviewView(webviewView);
    this.followFrame(vscode.debug.activeStackItem);
  }

  private broadcast(msg: { type: string; [key: string]: unknown }): void {
    this.view.postMessage(msg);
    this.popped.postMessage(msg);
  }

  async add(expr: string, reveal = false): Promise<void> {
    if (reveal) await this.revealPanel(true);
    this.broadcast({ type: "haltd:watch-add", expr, reveal });
  }

  async focusInputOrReveal(): Promise<void> {
    await this.revealPanel(false);
    this.broadcast({ type: "haltd:watch-focus" });
  }

  async revealPanel(preserveFocus = false): Promise<void> {
    if (this.popped.visible) {
      await this.popped.show({ chrome: "minimal" }, preserveFocus);
      return;
    }
    await this.view.reveal(preserveFocus);
  }

  revealOnDebugStart(): void {
    const autoOpen = vscode.workspace
      .getConfiguration("haltd")
      .get<boolean>("liveWatch.openOnDebugStart", true);
    if (!autoOpen || vscode.debug.activeDebugSession?.type !== DEBUG_TYPE) return;
    void this.revealPanel(true);
  }

  async popOut(): Promise<void> {
    await this.popped.show({ chrome: "minimal" }, false);
    this.followFrame(vscode.debug.activeStackItem);
  }

  async dockToPanel(): Promise<void> {
    this.popped.dispose();
    await this.view.reveal(false);
  }

  async configureColumnsPicker(): Promise<void> {
    const labels: Record<WatchColumnKey, string> = {
      type: "Type",
      address: "Address",
      rate: "Refresh Rate",
    };
    const configured = vscode.workspace
      .getConfiguration("haltd")
      .get<WatchColumnKey[]>("liveWatch.columns", [...ALL_OPTIONAL_COLUMNS]);
    const items = ALL_OPTIONAL_COLUMNS.map((key) => ({
      label: labels[key],
      key,
      picked: configured.includes(key),
    }));
    const picked = await vscode.window.showQuickPick(items, {
      canPickMany: true,
      placeHolder: "Select optional Live Watch columns (Expression & Value are always shown)",
    });
    if (!picked) return;
    const next = ALL_OPTIONAL_COLUMNS.filter((key) => picked.some((item) => item.key === key));
    await vscode.workspace
      .getConfiguration("haltd")
      .update("liveWatch.columns", next, vscode.ConfigurationTarget.Workspace)
      .then(undefined, () => undefined);
    this.broadcast({ type: "haltd:watch-columns", columns: next });
  }

  followFrame(item: vscode.DebugStackFrame | vscode.DebugThread | undefined): void {
    const frameId =
      item?.session.type === DEBUG_TYPE && "frameId" in item ? item.frameId : undefined;
    this.broadcast({
      type: "haltd:watch-frame",
      frameId,
      threadId: item?.session.type === DEBUG_TYPE ? item.threadId : undefined,
    });
  }

  refresh(): void {
    this.view.refresh();
    if (this.popped.visible) this.popped.postMessage({ type: "haltd:refresh" });
  }

  dispose(): void {
    this.view.dispose();
    this.popped.dispose();
  }
}
