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
  requestId: number;
  kind: "csv" | "hlrec" | "png" | "log";
  defaultFilename: string;
  params?: Record<string, unknown>;
  dataUrl?: string;
  textContent?: string;
}

/** A page served by the backend, shown inside the editor with native save-dialog bridge. */
export class BackendPanel {
  private panel: vscode.WebviewPanel | undefined;
  private themeSub: vscode.Disposable | undefined;
  private lastSaveDir: string | undefined;

  constructor(
    private readonly title: string,
    private readonly url: string,
    private readonly client?: DataClient,
    private readonly onError?: (error: unknown, context: string) => void,
  ) {}

  private defaultSaveUri(filename: string): vscode.Uri {
    const baseDir =
      this.lastSaveDir ?? vscode.workspace.workspaceFolders?.[0]?.uri.fsPath ?? os.homedir();
    return vscode.Uri.file(path.join(baseDir, filename));
  }

  private async handleSaveExport(req: SaveExportRequest): Promise<void> {
    const reply = (ok: boolean, message?: string, savedPath?: string) => {
      void this.panel?.webview.postMessage({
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
        : req.kind === "hlrec"
          ? { [vscode.l10n.t("Haltd Recording")]: ["hlrec"] }
          : req.kind === "log"
            ? { [vscode.l10n.t("Log Files")]: ["log", "txt"] }
            : { [vscode.l10n.t("PNG Image")]: ["png"] };

    try {
      const targetUri = await vscode.window.showSaveDialog({
        defaultUri: this.defaultSaveUri(req.defaultFilename),
        filters,
        saveLabel: vscode.l10n.t("Save {0}", req.kind.toUpperCase()),
      });
      if (!targetUri) {
        reply(false, "cancelled");
        return;
      }
      this.lastSaveDir = path.dirname(targetUri.fsPath);

      let summary = vscode.l10n.t("Saved {0}", path.basename(targetUri.fsPath));
      if (req.kind === "log") {
        fs.writeFileSync(targetUri.fsPath, req.textContent ?? "", "utf8");
      } else if (req.kind === "png") {
        const encoded = req.dataUrl?.split(",")[1];
        if (!encoded) {
          throw new Error("missing PNG image data");
        }
        fs.writeFileSync(targetUri.fsPath, Buffer.from(encoded, "base64"));
      } else if (req.kind === "hlrec") {
        if (!this.client) {
          throw new Error("data client unavailable");
        }
        await this.client.call("record.saveHlrec", {
          ...(req.params ?? {}),
          path: targetUri.fsPath,
        });
      } else {
        if (!this.client) {
          throw new Error("data client unavailable");
        }
        const res = await this.client.call<{ path: string; rows: number }>("record.export", {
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
      this.onError?.(error, `Export ${req.kind.toUpperCase()}`);
    }
  }

  async show(query?: Record<string, string>): Promise<void> {
    if (this.panel) {
      this.panel.reveal();
      if (query?.open) {
        void this.panel.webview.postMessage({
          type: "haltd:open-recording",
          target: query.open,
          ...(query.workspace ? { workspace: query.workspace } : {}),
        });
      } else if (query?.reload === "1") {
        void this.panel.webview.postMessage({
          type: "haltd:reload-series",
          ...(query.workspace ? { workspace: query.workspace } : {}),
        });
      } else if (query?.workspace) {
        void this.panel.webview.postMessage({
          type: "haltd:set-workspace",
          workspace: query.workspace,
        });
      }
      return;
    }
    const external = await vscode.env.asExternalUri(vscode.Uri.parse(this.url));
    const origin = `${external.scheme}://${external.authority}`;
    const initialKind = themeKindName(vscode.window.activeColorTheme.kind);
    const baseHref = external.toString(true);
    const qs = new URLSearchParams({
      theme: initialKind,
      lang: vscode.env.language,
      ...(query ?? {}),
    });
    const iframeSrc = `${baseHref}${baseHref.includes("?") ? "&" : "?"}${qs.toString()}`;
    this.panel = vscode.window.createWebviewPanel(
      `haltd.${this.title}`,
      this.title,
      vscode.ViewColumn.Beside,
      {
        enableScripts: true,
        retainContextWhenHidden: true,
      },
    );
    this.panel.webview.html = `<!doctype html>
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
        const VARS = [
          "--vscode-editor-background",
          "--vscode-editor-foreground",
          "--vscode-sideBar-background",
          "--vscode-sideBar-foreground",
          "--vscode-sideBarSectionHeader-background",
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
          "--vscode-editor-font-family"
        ];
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
        frame.addEventListener("load", () => sendTheme());
        window.addEventListener("message", (event) => {
          if (!event.data || typeof event.data !== "object") return;
          if (event.data.type === "haltd:request-theme") {
            sendTheme();
          } else if (event.data.type === "haltd:host-theme") {
            sendTheme(event.data.kind);
          } else if (event.data.type === "haltd:save-export") {
            vscodeApi.postMessage(event.data);
          } else if (
            event.data.type === "haltd:save-export-result" ||
            event.data.type === "haltd:open-recording" ||
            event.data.type === "haltd:set-workspace" ||
            event.data.type === "haltd:reload-series"
          ) {
            frame?.contentWindow?.postMessage(event.data, "*");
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
    this.panel.webview.onDidReceiveMessage((msg: unknown) => {
      if (
        msg &&
        typeof msg === "object" &&
        (msg as SaveExportRequest).type === "haltd:save-export"
      ) {
        void this.handleSaveExport(msg as SaveExportRequest);
      }
    });
    this.themeSub = vscode.window.onDidChangeActiveColorTheme((theme) => {
      void this.panel?.webview.postMessage({
        type: "haltd:host-theme",
        kind: themeKindName(theme.kind),
      });
    });
    this.panel.onDidDispose(() => {
      this.themeSub?.dispose();
      this.themeSub = undefined;
      this.panel = undefined;
    });
  }
}
