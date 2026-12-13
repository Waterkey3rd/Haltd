import * as crypto from "crypto";
import * as vscode from "vscode";
import type { HostToWebviewMessage, WebviewToHostMessage } from "../shared/liveWatchProtocol";
import { DEBUG_TYPE, type Surface } from "./types";

export interface LiveWatchSurfacesHost {
  onMessage(msg: WebviewToHostMessage, sender: vscode.Webview): Promise<void>;
  onSurfaceVisible(webview: vscode.Webview): void;
}

export class LiveWatchSurfaces implements vscode.Disposable {
  private view: vscode.WebviewView | undefined;
  private panel: vscode.WebviewPanel | undefined;

  constructor(
    private readonly extensionUri: vscode.Uri,
    private readonly host: LiveWatchSurfacesHost,
  ) {}

  activeSurfaces(): Surface[] {
    const list: Surface[] = [];
    if (this.view) {
      list.push({
        id: "view",
        webview: this.view.webview,
        isVisible: () => this.view?.visible ?? false,
      });
    }
    if (this.panel) {
      list.push({
        id: "panel",
        webview: this.panel.webview,
        isVisible: () => this.panel?.visible ?? false,
      });
    }
    return list;
  }

  visibleSurfaces(): Surface[] {
    return this.activeSurfaces().filter((surface) => surface.isVisible());
  }

  hasVisibleSurface(): boolean {
    return this.visibleSurfaces().length > 0;
  }

  sendTo(webview: vscode.Webview, message: HostToWebviewMessage): void {
    void webview.postMessage(message);
  }

  broadcast(message: HostToWebviewMessage): void {
    for (const surface of this.activeSurfaces()) {
      this.sendTo(surface.webview, message);
    }
  }

  broadcastVisible(message: HostToWebviewMessage, exclude?: vscode.Webview): void {
    for (const surface of this.visibleSurfaces()) {
      if (surface.webview !== exclude) {
        this.sendTo(surface.webview, message);
      }
    }
  }

  async revealSurfaceAndRow(id: number): Promise<void> {
    if (this.panel && this.panel.visible) {
      this.panel.reveal(undefined, true);
    } else if (this.view) {
      this.view.show(true);
    } else {
      await vscode.commands.executeCommand("haltd.liveWatch.focus");
    }
    this.broadcast({ type: "revealRow", id });
  }

  async focusInputOrReveal(): Promise<void> {
    if (this.panel && this.panel.visible) {
      this.panel.reveal();
    } else if (this.view) {
      this.view.show(false);
    } else {
      await vscode.commands.executeCommand("haltd.liveWatch.focus");
    }
    this.broadcast({ type: "focusAddInput" });
  }

  async revealPanel(preserveFocus = false): Promise<void> {
    if (this.panel && this.panel.visible) {
      this.panel.reveal(undefined, preserveFocus);
      this.host.onSurfaceVisible(this.panel.webview);
      return;
    }
    if (this.view) {
      this.view.show(preserveFocus);
      this.host.onSurfaceVisible(this.view.webview);
      return;
    }
    await vscode.commands.executeCommand("haltd.liveWatch.focus");
  }

  revealOnDebugStart(): void {
    const autoOpen = vscode.workspace
      .getConfiguration("haltd")
      .get<boolean>("liveWatch.openOnDebugStart", true);
    if (!autoOpen || vscode.debug.activeDebugSession?.type !== DEBUG_TYPE) {
      return;
    }
    if (this.panel) {
      this.panel.reveal(undefined, true);
      this.host.onSurfaceVisible(this.panel.webview);
      return;
    }
    if (this.view) {
      this.view.show(true);
      this.host.onSurfaceVisible(this.view.webview);
    } else {
      void vscode.commands.executeCommand("haltd.liveWatch.focus").then(undefined, () => undefined);
    }
  }

  async popOut(): Promise<void> {
    if (this.panel) {
      this.panel.reveal(vscode.ViewColumn.Beside);
      this.host.onSurfaceVisible(this.panel.webview);
      return;
    }
    const panel = vscode.window.createWebviewPanel(
      "haltd.liveWatchPanel",
      "Live Watch",
      vscode.ViewColumn.Beside,
      {
        enableScripts: true,
        retainContextWhenHidden: true,
        localResourceRoots: [vscode.Uri.joinPath(this.extensionUri, "dist")],
      },
    );
    panel.iconPath = vscode.Uri.joinPath(this.extensionUri, "resources", "livewatch.svg");
    this.panel = panel;
    panel.webview.onDidReceiveMessage((msg: WebviewToHostMessage) => {
      void this.host.onMessage(msg, panel.webview);
    });
    panel.onDidChangeViewState(() => {
      if (panel.visible) {
        this.host.onSurfaceVisible(panel.webview);
      }
    });
    panel.onDidDispose(() => {
      if (this.panel === panel) {
        this.panel = undefined;
      }
    });
    panel.webview.html = this.buildHtml(panel.webview, "panel");
  }

  async dockToPanel(): Promise<void> {
    this.panel?.dispose();
    this.panel = undefined;
    if (this.view) {
      this.view.show(false);
      this.host.onSurfaceVisible(this.view.webview);
    } else {
      await vscode.commands.executeCommand("haltd.liveWatch.focus");
    }
  }

  resolveWebviewView(webviewView: vscode.WebviewView): void {
    this.view = webviewView;
    webviewView.webview.options = {
      enableScripts: true,
      localResourceRoots: [vscode.Uri.joinPath(this.extensionUri, "dist")],
    };
    webviewView.webview.onDidReceiveMessage((msg: WebviewToHostMessage) => {
      void this.host.onMessage(msg, webviewView.webview);
    });
    webviewView.onDidChangeVisibility(() => {
      if (webviewView.visible) {
        this.host.onSurfaceVisible(webviewView.webview);
      }
    });
    webviewView.onDidDispose(() => {
      if (this.view === webviewView) {
        this.view = undefined;
      }
    });
    webviewView.webview.html = this.buildHtml(webviewView.webview, "panelView");
    this.host.onSurfaceVisible(webviewView.webview);
  }

  buildHtml(webview: vscode.Webview, surfaceKind: "panelView" | "panel"): string {
    const nonce = crypto.randomBytes(16).toString("hex");
    const scriptUri = webview.asWebviewUri(
      vscode.Uri.joinPath(this.extensionUri, "dist", "liveWatchApp.js"),
    );
    const styleUri = webview.asWebviewUri(
      vscode.Uri.joinPath(this.extensionUri, "dist", "liveWatchApp.css"),
    );
    const csp = [
      "default-src 'none'",
      `style-src ${webview.cspSource} 'unsafe-inline'`,
      `script-src 'nonce-${nonce}'`,
      `img-src ${webview.cspSource}`,
    ].join("; ");

    return `<!doctype html>
<html lang="en">
  <head>
    <meta charset="utf-8" />
    <meta http-equiv="Content-Security-Policy" content="${csp}" />
    <meta name="viewport" content="width=device-width, initial-scale=1.0" />
    <title>Live Watch</title>
    <link rel="stylesheet" href="${styleUri}" />
  </head>
  <body data-surface="${surfaceKind}">
    <div id="app"></div>
    <script nonce="${nonce}" src="${scriptUri}"></script>
  </body>
</html>`;
  }

  dispose(): void {
    this.panel?.dispose();
  }
}
