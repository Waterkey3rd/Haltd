/**
 * Unified VS Code Webview Host Bridge (Host Bridge Contract v1).
 *
 * Hosts ANY Haltd WebUI surface (`/timeline`, `/rtt`, `/?surface=watch&chrome=minimal`,
 * `/?surface=info&chrome=minimal`) inside either a `WebviewPanel` (editor tab) or a
 * `WebviewViewProvider` (Activity Bar / bottom Panel) using ONE thin iframe wrapper.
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
  kind: "csv" | "png" | "gif" | "log";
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

const OUTBOUND = [
  "haltd:operator-request",
  "haltd:save-export",
  "haltd:open-source",
  "haltd:pick-path",
  "haltd:host-action",
];
const INBOUND = [
  "haltd:save-export-result",
  "haltd:pick-path-result",
  "haltd:open-recording",
  "haltd:set-workspace",
  "haltd:reload-series",
  "haltd:refresh",
  "haltd:info-view",
  "haltd:watch-add",
  "haltd:watch-focus",
  "haltd:watch-frame",
  "haltd:watch-columns",
];
const THEME_VARS = [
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
  "--vscode-font-size",
];

export function buildHostIframeHtml(origin: string, iframeSrc: string): string {
  return `<!doctype html><html><head>
<meta http-equiv="Content-Security-Policy" content="default-src 'none'; frame-src ${origin}; style-src 'unsafe-inline'; script-src 'unsafe-inline';" />
<style>html,body,iframe{width:100%;height:100%;margin:0;padding:0;border:0;overflow:hidden;background:var(--vscode-editor-background);}</style>
</head><body><iframe id="frame" src="${iframeSrc}"></iframe><script>(()=>{
const api=acquireVsCodeApi(),frame=document.getElementById("frame"),OUT=new Set(${JSON.stringify(OUTBOUND)}),IN=new Set(${JSON.stringify(INBOUND)}),VARS=${JSON.stringify(THEME_VARS)};
let ready=false;const q=[];
const kind=o=>o||(document.body.classList.contains("vscode-high-contrast-light")?"hc-light":document.body.classList.contains("vscode-high-contrast")?"hc-dark":document.body.classList.contains("vscode-light")?"light":"dark");
function sendTheme(o){if(!frame?.contentWindow)return;const s=getComputedStyle(document.documentElement),vars={};for(const v of VARS){const val=s.getPropertyValue(v).trim();if(val)vars[v]=val;}frame.contentWindow.postMessage({type:"haltd:vscode-theme",kind:kind(o),themeName:document.body.dataset.vscodeThemeName||"",vars,saveImageFormats:["png","gif"]},${JSON.stringify(origin)});}
function flush(){if(!frame?.contentWindow)return;ready=true;while(q.length)frame.contentWindow.postMessage(q.shift(),"*");}
frame.addEventListener("load",()=>{sendTheme();flush();});
window.addEventListener("message",e=>{const d=e.data;if(!d||typeof d!=="object")return;if(e.source===frame?.contentWindow){if(e.origin!==${JSON.stringify(origin)})return;if(d.type==="haltd:bridge-ready"){sendTheme();flush();}else if(d.type==="haltd:request-theme"){sendTheme();}else if(OUT.has(d.type)){api.postMessage(d);}return;}if(d.type==="haltd:operator"){frame?.contentWindow?.postMessage(d,${JSON.stringify(origin)});}else if(d.type==="haltd:host-theme"){sendTheme(d.kind);}else if(IN.has(d.type)){ready&&frame?.contentWindow?frame.contentWindow.postMessage(d,${JSON.stringify(origin)}):q.push(d);}});
const mo=new MutationObserver(()=>sendTheme());
mo.observe(document.documentElement,{attributes:true,attributeFilter:["style","class"]});
mo.observe(document.body,{attributes:true,attributeFilter:["class","data-vscode-theme-kind","data-vscode-theme-name"]});
})();</script></body></html>`;
}

function escapeHtml(text: string): string {
  return text.replace(/[&<>"]/g, (c) =>
    c === "&" ? "&amp;" : c === "<" ? "&lt;" : c === ">" ? "&gt;" : "&quot;",
  );
}

function buildStatusHtml(message: string, withRetry = false): string {
  const esc = escapeHtml(message);
  const retry = withRetry
    ? `<button id="retry">Retry</button><script>const api=acquireVsCodeApi();document.getElementById("retry").onclick=()=>api.postMessage({type:"haltd:retry-mount"});</script>`
    : "";
  return `<!doctype html><html><head><meta http-equiv="Content-Security-Policy" content="default-src 'none'; style-src 'unsafe-inline'; script-src 'unsafe-inline';" />
<style>body{font-family:var(--vscode-font-family);font-size:12px;color:var(--vscode-foreground);background:var(--vscode-sideBar-background);padding:14px;margin:0}p{color:var(--vscode-descriptionForeground);margin:0 0 10px;line-height:1.5}button{background:var(--vscode-button-background);color:var(--vscode-button-foreground);border:0;padding:5px 12px;border-radius:3px;cursor:pointer}</style>
</head><body><p>${esc}</p>${retry}</body></html>`;
}

async function resolveIframeTarget(rawUrl: string, extraQuery?: Record<string, string>) {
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
  return { origin, iframeSrc: `${baseHref}${baseHref.includes("?") ? "&" : "?"}${qs.toString()}` };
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
  const imageKind = req.kind === "png" || req.kind === "gif" ? req.kind : null;
  const filters: Record<string, string[]> =
    req.kind === "csv"
      ? { [vscode.l10n.t("CSV Files")]: ["csv"] }
      : req.kind === "log"
        ? { [vscode.l10n.t("Log Files")]: ["log", "txt"] }
        : req.kind === "gif"
          ? { [vscode.l10n.t("GIF Image")]: ["gif"] }
          : { [vscode.l10n.t("PNG Image")]: ["png"] };
  try {
    if (!imageKind && req.kind !== "csv" && req.kind !== "log")
      throw new Error("unsupported export format");
    if (
      typeof req.defaultFilename !== "string" ||
      !req.defaultFilename ||
      req.defaultFilename.length > 200 ||
      /[\\/]/.test(req.defaultFilename) ||
      Array.from(req.defaultFilename).some((char) => char.charCodeAt(0) < 32) ||
      req.defaultFilename === "." ||
      req.defaultFilename === ".."
    ) {
      throw new Error("invalid export filename");
    }
    const image = imageKind ? decodeImageExport(imageKind, req.dataUrl) : null;
    const baseDir =
      state?.lastSaveDir ?? vscode.workspace.workspaceFolders?.[0]?.uri.fsPath ?? os.homedir();
    const targetUri = await vscode.window.showSaveDialog({
      defaultUri: vscode.Uri.file(path.join(baseDir, req.defaultFilename)),
      filters,
      saveLabel: vscode.l10n.t("Save {0}", req.kind.toUpperCase()),
    });
    if (!targetUri) return reply(false, "cancelled");
    if (state) state.lastSaveDir = path.dirname(targetUri.fsPath);

    let summary = vscode.l10n.t("Saved {0}", path.basename(targetUri.fsPath));
    if (req.kind === "log") {
      fs.writeFileSync(targetUri.fsPath, req.textContent ?? "", "utf8");
    } else if (image) {
      const staging = await fs.promises.mkdtemp(
        path.join(path.dirname(targetUri.fsPath), ".haltd-image-"),
      );
      const temp = path.join(staging, "image");
      try {
        await fs.promises.writeFile(temp, image);
        await fs.promises.rename(temp, targetUri.fsPath);
      } finally {
        await fs.promises.rm(staging, { recursive: true, force: true }).catch(() => {});
      }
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
    const choice = await vscode.window.showInformationMessage(
      `Haltd: ${summary}`,
      ...(imageKind ? [revealBtn] : [openFileBtn, revealBtn]),
    );
    if (choice === openFileBtn) {
      await vscode.window.showTextDocument(await vscode.workspace.openTextDocument(targetUri), {
        preview: false,
      });
    } else if (choice === revealBtn) {
      await vscode.commands.executeCommand("revealFileInOS", targetUri);
    }
  } catch (error) {
    reply(false, error instanceof Error ? error.message : String(error));
    onError?.(error, typeof req.kind === "string" ? `Export ${req.kind.toUpperCase()}` : "Export");
  }
}

function decodeImageExport(kind: "png" | "gif", dataUrl: string | undefined): Buffer {
  const prefix = `data:image/${kind};base64,`;
  const limit = (kind === "gif" ? 8 : 32) * 1024 * 1024;
  if (
    typeof dataUrl !== "string" ||
    !dataUrl.startsWith(prefix) ||
    dataUrl.length > prefix.length + Math.ceil(limit / 3) * 4
  ) {
    throw new Error("invalid image format or size");
  }
  const image = Buffer.from(dataUrl.slice(prefix.length), "base64");
  const signature =
    kind === "png" ? image.subarray(0, 8).toString("hex") : image.subarray(0, 6).toString("ascii");
  if (
    image.length > limit ||
    !(kind === "png"
      ? signature === "89504e470d0a1a0a"
      : signature === "GIF89a" || signature === "GIF87a")
  ) {
    throw new Error("invalid image format or size");
  }
  return image;
}

function bindOperator(view: vscode.WebviewPanel | vscode.WebviewView, client?: DataClient) {
  if (!client) return;
  const send = (msg: HostBridgeInbound) => void view.webview.postMessage(msg);
  client.on("operator", send);
  view.onDidDispose(() => client.off("operator", send));
}

function dispatchBridgeMessage(
  msg: unknown,
  webview: vscode.Webview,
  label: string,
  saveState: { lastSaveDir?: string },
  client?: DataClient,
  onHostMessage?: HostBridgeHandler,
  onError?: (error: unknown, context: string) => void,
  onRetry?: () => void,
): void {
  if (!msg || typeof msg !== "object") return;
  const typed = msg as HostBridgeInbound;
  if (typed.type === "haltd:operator-request" && client) {
    void webview.postMessage(client.operatorMessage());
    return;
  }
  if (typed.type === "haltd:retry-mount") {
    onRetry?.();
    return;
  }
  if (typed.type === "haltd:save-export") {
    void handleSaveExportMessage(
      typed as unknown as SaveExportRequest,
      webview,
      client,
      onError,
      saveState,
    );
  } else if (onHostMessage) {
    void onHostMessage(typed, webview).catch((err) => onError?.(err, label));
  }
}

/** A daemon-served WebUI surface hosted inside a VS Code editor tab (`WebviewPanel`). */
export class BackendPanel {
  private panel?: vscode.WebviewPanel;
  private themeSub?: vscode.Disposable;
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
    if (this.client) await this.client.ensureConnected();
    const { origin, iframeSrc } = await resolveIframeTarget(this.url, query);
    const panel = vscode.window.createWebviewPanel(
      this.options?.viewType ?? `haltd.${this.title}`,
      this.title,
      { viewColumn: vscode.ViewColumn.Beside, preserveFocus },
      { enableScripts: true, retainContextWhenHidden: true },
    );
    if (this.options?.iconPath) panel.iconPath = this.options.iconPath;
    this.panel = panel;
    bindOperator(panel, this.client);
    panel.webview.html = buildHostIframeHtml(origin, iframeSrc);
    panel.webview.onDidReceiveMessage((msg) =>
      dispatchBridgeMessage(
        msg,
        panel.webview,
        this.title,
        this.saveState,
        this.client,
        this.options?.onHostMessage,
        this.onError,
      ),
    );
    this.themeSub = vscode.window.onDidChangeActiveColorTheme((t) =>
      this.postMessage({ type: "haltd:host-theme", kind: themeKindName(t.kind) }),
    );
    panel.onDidDispose(() => {
      this.themeSub?.dispose();
      this.themeSub = undefined;
      if (this.panel === panel) this.panel = undefined;
    });
  }
}

/** A daemon-served WebUI surface hosted inside a VS Code sidebar/panel (`WebviewViewProvider`). */
export class BackendViewProvider implements vscode.WebviewViewProvider, vscode.Disposable {
  private view?: vscode.WebviewView;
  private themeSub?: vscode.Disposable;
  private openListener?: () => void;
  private mounted = false;
  private mounting = false;
  private readonly pending: HostBridgeInbound[] = [];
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
    if (this.view && this.mounted) void this.view.webview.postMessage(msg);
    else this.pending.push(msg);
  }
  async reveal(preserveFocus = false): Promise<void> {
    if (this.view) this.view.show(preserveFocus);
    else await vscode.commands.executeCommand(`${this.viewId}.focus`);
  }
  refresh(): void {
    if (this.view?.visible && this.mounted) this.postMessage({ type: "haltd:refresh" });
  }

  resolveWebviewView(webviewView: vscode.WebviewView): void {
    this.view = webviewView;
    bindOperator(webviewView, this.client);
    this.mounted = false;
    webviewView.webview.options = { enableScripts: true };
    webviewView.webview.onDidReceiveMessage((msg) =>
      dispatchBridgeMessage(
        msg,
        webviewView.webview,
        this.viewId,
        this.saveState,
        this.client,
        this.onHostMessage,
        this.onError,
        () => void this.mountIframe(webviewView),
      ),
    );
    this.themeSub?.dispose();
    this.themeSub = vscode.window.onDidChangeActiveColorTheme((t) =>
      this.postMessage({ type: "haltd:host-theme", kind: themeKindName(t.kind) }),
    );
    if (this.openListener) this.client.off("open", this.openListener);
    this.openListener = () => {
      if (!this.mounted && !this.mounting && this.view === webviewView) {
        void this.mountIframe(webviewView);
      }
    };
    this.client.on("open", this.openListener);
    webviewView.onDidChangeVisibility(() => {
      if (webviewView.visible && this.mounted) this.postMessage({ type: "haltd:refresh" });
    });
    webviewView.onDidDispose(() => {
      this.themeSub?.dispose();
      this.themeSub = undefined;
      if (this.openListener) {
        this.client.off("open", this.openListener);
        this.openListener = undefined;
      }
      if (this.view === webviewView) {
        this.view = undefined;
        this.mounted = false;
        this.mounting = false;
      }
    });
    void this.mountIframe(webviewView);
  }

  private async mountIframe(webviewView: vscode.WebviewView): Promise<void> {
    if (this.mounting) return;
    this.mounting = true;
    if (!this.mounted && this.view === webviewView) {
      webviewView.webview.html = buildStatusHtml(vscode.l10n.t("Connecting to Haltd daemon..."));
    }
    try {
      await this.client.ensureConnected();
      const { origin, iframeSrc } = await resolveIframeTarget(this.url, { chrome: "minimal" });
      if (this.view !== webviewView) return;
      webviewView.webview.html = buildHostIframeHtml(origin, iframeSrc);
      this.mounted = true;
      while (this.pending.length) void webviewView.webview.postMessage(this.pending.shift());
    } catch (err) {
      if (this.view === webviewView) {
        webviewView.webview.html = buildStatusHtml(
          vscode.l10n.t(
            "Unable to connect to Haltd daemon: {0}",
            err instanceof Error ? err.message : String(err),
          ),
          true,
        );
      }
    } finally {
      this.mounting = false;
    }
  }

  dispose(): void {
    this.themeSub?.dispose();
    this.themeSub = undefined;
    if (this.openListener) {
      this.client.off("open", this.openListener);
      this.openListener = undefined;
    }
  }
}
