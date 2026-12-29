/**
 * Unified VS Code Webview Host Bridge (Host Bridge Contract v1).
 *
 * Hosts ANY Haltd WebUI surface (`/timeline`, `/rtt`, `/?surface=watch&chrome=minimal`,
 * `/?surface=info&chrome=minimal`) inside either a `WebviewPanel` (editor tab) or a
 * `WebviewViewProvider` (Activity Bar / bottom Panel) using ONE thin iframe wrapper,
 * zero duplicate frontend bundles, and queued bidirectional `postMessage` delivery.
 */

import * as fs from "fs";
import * as os from "os";
import * as path from "path";
import * as vscode from "vscode";
import type { DataClient } from "./dataClient";

export function themeKindName(kind: vscode.ColorThemeKind): string {
  switch (kind) {
    case vscode.ColorThemeKind.Light:
      return "light";
    case vscode.ColorThemeKind.HighContrast:
      return "hc-dark";
    case vscode.ColorThemeKind.HighContrastLight:
      return "hc-light";
    default:
      return "dark";
  }
}

export interface SaveExportRequest {
  type: "haltd:save-export";
  requestId: number | string;
  kind: "csv" | "png" | "log";
  defaultFilename: string;
  params?: Record<string, unknown>;
  dataUrl?: string;
  textContent?: string;
}

export interface HostBridgeInbound {
  type: string;
  [key: string]: unknown;
}

export type HostBridgeHandler = (msg: HostBridgeInbound, webview: vscode.Webview) => Promise<void>;

const HOST_BRIDGE_OUTBOUND_TYPES = [
  "haltd:save-export",
  "haltd:open-source",
  "haltd:pick-path",
  "haltd:host-action",
] as const;

const HOST_BRIDGE_INBOUND_TYPES = [
  "haltd:save-export-result",
  "haltd:pick-path-result",
  "haltd:open-recording",
  "haltd:set-workspace",
  "haltd:reload-series",
  "haltd:refresh",
  "haltd:info-view",
  "haltd:watch-add",
  "haltd:watch-focus",
  "haltd:watch-columns",
] as const;

export function buildHostIframeHtml(origin: string, iframeSrc: string): string {
  const outbound = JSON.stringify(HOST_BRIDGE_OUTBOUND_TYPES);
  const inbound = JSON.stringify(HOST_BRIDGE_INBOUND_TYPES);
  return `<!doctype html>
<html>
  <head>
    <meta http-equiv="Content-Security-Policy" content="default-src 'none'; frame-src ${origin}; style-src 'unsafe-inline'; script-src 'unsafe-inline';" />
    <style>html, body, iframe { width: 100%; height: 100%; margin: 0; padding: 0; border: 0; overflow: hidden; background: var(--vscode-editor-background); }</style>
  </head>
  <body>
    <iframe id="frame" src="${iframeSrc}"></iframe>
    <script>
      (() => {
        const vscodeApi = acquireVsCodeApi();
        const frame = document.getElementById("frame");
        const OUTBOUND = new Set(${outbound});
        const INBOUND = new Set(${inbound});
        const VARS = [
          "--vscode-editor-background",
          "--vscode-editor-foreground",
          "--vscode-sideBar-background",
          "--vscode-sideBar-foreground",
          "--vscode-sideBarSectionHeader-background",
          "--vscode-panel-background",
          "--vscode-panel-border",
          "--vscode-widget-border",
          "--vscode-input-background",
          "--vscode-input-foreground",
          "--vscode-input-border",
          "--vscode-button-background",
          "--vscode-button-foreground",
          "--vscode-button-hoverBackground",
          "--vscode-focusBorder",
          "--vscode-descriptionForeground",
          "--vscode-errorForeground",
          "--vscode-editorWarning-foreground",
          "--vscode-list-hoverBackground",
          "--vscode-badge-background",
          "--vscode-badge-foreground",
          "--vscode-font-family",
          "--vscode-editor-font-family",
          "--vscode-font-size"
        ];
        let frameReady = false;
        const queued = [];

        function detectKind(overrideKind) {
          if (overrideKind) return overrideKind;
          const cl = document.body.classList;
          if (cl.contains("vscode-high-contrast-light")) return "hc-light";
          if (cl.contains("vscode-high-contrast")) return "hc-dark";
          if (cl.contains("vscode-light")) return "light";
          return "dark";
        }
        function sendTheme(overrideKind) {
          if (!frame || !frame.contentWindow) return;
          const style = getComputedStyle(document.documentElement);
          const vars = {};
          for (const name of VARS) {
            const val = style.getPropertyValue(name).trim();
            if (val) vars[name] = val;
          }
          frame.contentWindow.postMessage({
            type: "haltd:vscode-theme",
            kind: detectKind(overrideKind),
            themeName: document.body.dataset.vscodeThemeName || "",
            vars
          }, "*");
        }
        function flushQueued() {
          if (!frame || !frame.contentWindow) return;
          frameReady = true;
          while (queued.length > 0) {
            frame.contentWindow.postMessage(queued.shift(), "*");
          }
        }
        frame.addEventListener("load", () => {
          sendTheme();
          flushQueued();
        });
        window.addEventListener("message", (event) => {
          const data = event.data;
          if (!data || typeof data !== "object") return;
          if (data.type === "haltd:bridge-ready") {
            sendTheme();
            flushQueued();
          } else if (data.type === "haltd:request-theme") {
            sendTheme();
          } else if (data.type === "haltd:host-theme") {
            sendTheme(data.kind);
          } else if (OUTBOUND.has(data.type)) {
            vscodeApi.postMessage(data);
          } else if (INBOUND.has(data.type)) {
            if (frameReady && frame && frame.contentWindow) {
              frame.contentWindow.postMessage(data, "*");
            } else {
              queued.push(data);
            }
          }
        });
        const observer = new MutationObserver(() => sendTheme());
        observer.observe(document.documentElement, { attributes: true, attributeFilter: ["style", "class"] });
        observer.observe(document.body, {
          attributes: true,
          attributeFilter: ["class", "data-vscode-theme-kind", "data-vscode-theme-name"]
        });
      })();
    </script>
  </body>
</html>`;
}

function buildErrorHtml(message: string): string {
  const escaped = message.replace(/[&<>"]/g, (c) =>
    c === "&" ? "&amp;" : c === "<" ? "&lt;" : c === ">" ? "&gt;" : "&quot;",
  );
  return `<!doctype html>
<html>
  <head>
    <meta http-equiv="Content-Security-Policy" content="default-src 'none'; style-src 'unsafe-inline'; script-src 'unsafe-inline';" />
    <style>
      body { font-family: var(--vscode-font-family); font-size: 12px; color: var(--vscode-foreground); background: var(--vscode-sideBar-background); padding: 14px; margin: 0; }
      p { color: var(--vscode-descriptionForeground); margin: 0 0 10px; line-height: 1.5; }
      button { background: var(--vscode-button-background); color: var(--vscode-button-foreground); border: 0; padding: 5px 12px; border-radius: 3px; cursor: pointer; }
    </style>
  </head>
  <body>
    <p>${escaped}</p>
    <button id="retry">Retry</button>
    <script>
      const api = acquireVsCodeApi();
      document.getElementById("retry").onclick = () => api.postMessage({ type: "haltd:retry-mount" });
    </script>
  </body>
</html>`;
}

async function resolveIframeTarget(
  rawUrl: string,
  extraQuery?: Record<string, string>,
): Promise<{ origin: string; iframeSrc: string }> {
  const external = await vscode.env.asExternalUri(vscode.Uri.parse(rawUrl));
  const origin = `${external.scheme}://${external.authority}`;
  const baseHref = external.toString(true);
  const ws = vscode.workspace.workspaceFolders?.[0]?.uri.fsPath;
  const qs = new URLSearchParams({
    theme: themeKindName(vscode.window.activeColorTheme.kind),
    lang: vscode.env.language,
    ...(ws ? { workspace: ws } : {}),
    ...(extraQuery ?? {}),
  });
  return {
    origin,
    iframeSrc: `${baseHref}${baseHref.includes("?") ? "&" : "?"}${qs.toString()}`,
  };
}

export async function handleSaveExportMessage(
  req: SaveExportRequest,
  webview: vscode.Webview,
  client?: DataClient,
  onError?: (error: unknown, context: string) => void,
  state?: { lastSaveDir?: string },
): Promise<void> {
  const reply = (ok: boolean, message?: string, savedPath?: string) => {
    void webview.postMessage({
      type: "haltd:save-export-result",
      requestId: req.requestId,
      ok,
      message,
      path: savedPath,
    });
  };

  const filters: Record<string, string[]> =
    req.kind === "csv"
      ? { [vscode.l10n.t("CSV Files")]: ["csv"] }
      : req.kind === "log"
        ? { [vscode.l10n.t("Log Files")]: ["log", "txt"] }
        : { [vscode.l10n.t("PNG Image")]: ["png"] };

  try {
    const baseDir =
      state?.lastSaveDir ?? vscode.workspace.workspaceFolders?.[0]?.uri.fsPath ?? os.homedir();
    const targetUri = await vscode.window.showSaveDialog({
      defaultUri: vscode.Uri.file(path.join(baseDir, req.defaultFilename)),
      filters,
      saveLabel: vscode.l10n.t("Save {0}", req.kind.toUpperCase()),
    });
    if (!targetUri) {
      reply(false, "cancelled");
      return;
    }
    if (state) state.lastSaveDir = path.dirname(targetUri.fsPath);

    let summary = vscode.l10n.t("Saved {0}", path.basename(targetUri.fsPath));
    if (req.kind === "log") {
      fs.writeFileSync(targetUri.fsPath, req.textContent ?? "", "utf8");
    } else if (req.kind === "png") {
      const encoded = req.dataUrl?.split(",")[1];
      if (!encoded) throw new Error("missing PNG image data");
      fs.writeFileSync(targetUri.fsPath, Buffer.from(encoded, "base64"));
    } else {
      if (!client) throw new Error("data client unavailable");
      const res = await client.call<{ path: string; rows: number }>("export.csv", {
        format: "csv",
        ...(req.params ?? {}),
        path: targetUri.fsPath,
      });
      summary = vscode.l10n.t(
        "Exported {0} rows to {1}",
        String(res.rows),
        path.basename(targetUri.fsPath),
      );
    }

    reply(true, summary, targetUri.fsPath);
    const openFileBtn = vscode.l10n.t("Open File");
    const revealBtn = vscode.l10n.t("Reveal in Folder");
    const actionButtons =
      req.kind === "csv" || req.kind === "log" ? [openFileBtn, revealBtn] : [revealBtn];
    const choice = await vscode.window.showInformationMessage(
      `Haltd: ${summary}`,
      ...actionButtons,
    );
    if (choice === openFileBtn) {
      const doc = await vscode.workspace.openTextDocument(targetUri);
      await vscode.window.showTextDocument(doc, { preview: false });
    } else if (choice === revealBtn) {
      await vscode.commands.executeCommand("revealFileInOS", targetUri);
    }
  } catch (error) {
    const msg = error instanceof Error ? error.message : String(error);
    reply(false, msg);
    onError?.(error, `Export ${req.kind.toUpperCase()}`);
  }
}

/** A daemon-served WebUI surface hosted inside a VS Code editor tab (`WebviewPanel`). */
export class BackendPanel {
  private panel: vscode.WebviewPanel | undefined;
  private themeSub: vscode.Disposable | undefined;
  private readonly saveState: { lastSaveDir?: string } = {};

  constructor(
    private readonly title: string,
    private readonly url: string,
    private readonly client?: DataClient,
    private readonly onError?: (error: unknown, context: string) => void,
    private readonly options?: {
      viewType?: string;
      iconPath?: vscode.Uri;
      onHostMessage?: HostBridgeHandler;
    },
  ) {}

  get visible(): boolean {
    return Boolean(this.panel?.visible);
  }

  postMessage(msg: HostBridgeInbound): void {
    void this.panel?.webview.postMessage(msg);
  }

  dispose(): void {
    this.panel?.dispose();
  }

  async show(query?: Record<string, string>, preserveFocus = false): Promise<void> {
    if (this.panel) {
      this.panel.reveal(undefined, preserveFocus);
      if (query?.open) {
        this.postMessage({
          type: "haltd:open-recording",
          target: query.open,
          ...(query.workspace ? { workspace: query.workspace } : {}),
        });
      } else if (query?.reload === "1") {
        this.postMessage({
          type: "haltd:reload-series",
          ...(query.workspace ? { workspace: query.workspace } : {}),
        });
      } else if (query?.workspace) {
        this.postMessage({ type: "haltd:set-workspace", workspace: query.workspace });
      }
      return;
    }

    if (this.client) {
      await this.client.ensureConnected();
    }
    const { origin, iframeSrc } = await resolveIframeTarget(this.url, query);
    const panel = vscode.window.createWebviewPanel(
      this.options?.viewType ?? `haltd.${this.title}`,
      this.title,
      { viewColumn: vscode.ViewColumn.Beside, preserveFocus },
      { enableScripts: true, retainContextWhenHidden: true },
    );
    if (this.options?.iconPath) panel.iconPath = this.options.iconPath;
    this.panel = panel;
    panel.webview.html = buildHostIframeHtml(origin, iframeSrc);
    panel.webview.onDidReceiveMessage((msg: unknown) => {
      if (!msg || typeof msg !== "object") return;
      const typed = msg as HostBridgeInbound;
      if (typed.type === "haltd:save-export") {
        void handleSaveExportMessage(
          typed as unknown as SaveExportRequest,
          panel.webview,
          this.client,
          this.onError,
          this.saveState,
        );
      } else if (this.options?.onHostMessage) {
        void this.options.onHostMessage(typed, panel.webview).catch((err) => {
          this.onError?.(err, this.title);
        });
      }
    });
    this.themeSub = vscode.window.onDidChangeActiveColorTheme((theme) => {
      this.postMessage({ type: "haltd:host-theme", kind: themeKindName(theme.kind) });
    });
    panel.onDidDispose(() => {
      this.themeSub?.dispose();
      this.themeSub = undefined;
      if (this.panel === panel) this.panel = undefined;
    });
  }
}

/** A daemon-served WebUI surface hosted inside a VS Code sidebar/panel (`WebviewViewProvider`). */
export class BackendViewProvider implements vscode.WebviewViewProvider, vscode.Disposable {
  private view: vscode.WebviewView | undefined;
  private themeSub: vscode.Disposable | undefined;
  private mounted = false;
  private readonly pendingMessages: HostBridgeInbound[] = [];
  private readonly saveState: { lastSaveDir?: string } = {};

  constructor(
    private readonly viewId: string,
    private readonly url: string,
    private readonly client: DataClient,
    private readonly onHostMessage: HostBridgeHandler,
    private readonly onError?: (error: unknown, context: string) => void,
  ) {}

  get visible(): boolean {
    return Boolean(this.view?.visible);
  }

  postMessage(msg: HostBridgeInbound): void {
    if (this.view && this.mounted) {
      void this.view.webview.postMessage(msg);
    } else {
      this.pendingMessages.push(msg);
    }
  }

  async reveal(preserveFocus = false): Promise<void> {
    if (this.view) {
      this.view.show(preserveFocus);
    } else {
      await vscode.commands.executeCommand(`${this.viewId}.focus`);
    }
  }

  refresh(): void {
    if (this.view?.visible && this.mounted) {
      this.postMessage({ type: "haltd:refresh" });
    }
  }

  resolveWebviewView(webviewView: vscode.WebviewView): void {
    this.view = webviewView;
    this.mounted = false;
    webviewView.webview.options = { enableScripts: true };
    webviewView.webview.onDidReceiveMessage((msg: unknown) => {
      if (!msg || typeof msg !== "object") return;
      const typed = msg as HostBridgeInbound;
      if (typed.type === "haltd:retry-mount") {
        void this.mountIframe(webviewView);
      } else if (typed.type === "haltd:save-export") {
        void handleSaveExportMessage(
          typed as unknown as SaveExportRequest,
          webviewView.webview,
          this.client,
          this.onError,
          this.saveState,
        );
      } else {
        void this.onHostMessage(typed, webviewView.webview).catch((err) => {
          this.onError?.(err, this.viewId);
        });
      }
    });
    this.themeSub?.dispose();
    this.themeSub = vscode.window.onDidChangeActiveColorTheme((theme) => {
      this.postMessage({ type: "haltd:host-theme", kind: themeKindName(theme.kind) });
    });
    webviewView.onDidChangeVisibility(() => {
      if (webviewView.visible && this.mounted) {
        this.postMessage({ type: "haltd:refresh" });
      }
    });
    webviewView.onDidDispose(() => {
      this.themeSub?.dispose();
      this.themeSub = undefined;
      if (this.view === webviewView) {
        this.view = undefined;
        this.mounted = false;
      }
    });
    void this.mountIframe(webviewView);
  }

  private async mountIframe(webviewView: vscode.WebviewView): Promise<void> {
    try {
      await this.client.ensureConnected();
      const { origin, iframeSrc } = await resolveIframeTarget(this.url, { chrome: "minimal" });
      if (this.view !== webviewView) return;
      webviewView.webview.html = buildHostIframeHtml(origin, iframeSrc);
      this.mounted = true;
      while (this.pendingMessages.length > 0) {
        const next = this.pendingMessages.shift();
        if (next) void webviewView.webview.postMessage(next);
      }
    } catch (err) {
      const msg = err instanceof Error ? err.message : String(err);
      if (this.view === webviewView) {
        webviewView.webview.html = buildErrorHtml(
          vscode.l10n.t("Unable to connect to Haltd daemon: {0}", msg),
        );
      }
    }
  }

  dispose(): void {
    this.themeSub?.dispose();
    this.themeSub = undefined;
  }
}
