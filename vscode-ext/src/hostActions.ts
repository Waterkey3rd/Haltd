/**
 * VS Code implementation of Host Bridge Contract v1 native IDE actions
 * (`openSource`, `pickPath`, `openYaml`, `viewMemory`, `toggleWatchpoint`, etc.).
 */

import * as fs from "fs";
import * as path from "path";
import * as vscode from "vscode";
import type { HostBridgeHandler, HostBridgeInbound } from "./backendPanel";
import type { DataClient } from "./dataClient";
import { DEBUG_TYPE, primaryWorkspaceRoot } from "./debugSession";
import type { DiagnosticsManager } from "./errors";
import type { PathsInfo } from "./shared/protocol";

export interface HostActionsDeps {
  client: DataClient;
  diagnostics: DiagnosticsManager;
  onAddToLiveWatch: (expr: string) => Promise<void>;
  onAddToTimeline: (exprs: string[]) => Promise<void>;
  onPopOutLiveWatch: () => Promise<void>;
  onDockLiveWatch: () => Promise<void>;
}

function formatMemoryDump(baseAddrStr: string, base64Data: string): string {
  const bytes = Buffer.from(base64Data, "base64");
  const base = Number.parseInt(baseAddrStr, 16) || 0;
  const lines: string[] = [];
  for (let offset = 0; offset < bytes.length; offset += 16) {
    const addr = (base + offset) >>> 0;
    const hexParts: string[] = [];
    let ascii = "";
    for (let i = 0; i < 16; i++) {
      if (offset + i < bytes.length) {
        const b = bytes[offset + i];
        hexParts.push(b.toString(16).padStart(2, "0"));
        ascii += b >= 0x20 && b <= 0x7e ? String.fromCharCode(b) : ".";
      } else {
        hexParts.push("  ");
        ascii += " ";
      }
      if (i === 7) hexParts.push("");
    }
    lines.push(`0x${addr.toString(16).padStart(8, "0")}:  ${hexParts.join(" ")}   |${ascii}|`);
  }
  return lines.join("\n");
}

async function openMemoryView(address: string, name: string): Promise<void> {
  const session = vscode.debug.activeDebugSession;
  if (!session || session.type !== DEBUG_TYPE) {
    throw new Error("No active Haltd debug session");
  }
  const commands = await vscode.commands.getCommands(true);
  if (commands.includes("workbench.debug.viewlet.action.viewMemory")) {
    try {
      await vscode.commands.executeCommand("workbench.debug.viewlet.action.viewMemory", {
        sessionId: session.id,
        variable: { memoryReference: address },
      });
      return;
    } catch {
      // Fall through to built-in hex preview if hex editor extension is absent
    }
  }
  const reply = (await session.customRequest("readMemory", {
    memoryReference: address,
    offset: 0,
    count: 256,
  })) as { address?: string; data?: string };
  const dump = reply.data
    ? formatMemoryDump(reply.address ?? address, reply.data)
    : `${address}: <unreadable>`;
  const doc = await vscode.workspace.openTextDocument({
    language: "plaintext",
    content: `// Memory snapshot for ${name} @ ${reply.address ?? address} (256 bytes)\n\n${dump}\n`,
  });
  await vscode.window.showTextDocument(doc, { preview: true });
}

export function createHostBridgeHandler(deps: HostActionsDeps): HostBridgeHandler {
  return async (msg: HostBridgeInbound, webview: vscode.Webview) => {
    const root = primaryWorkspaceRoot();

    if (msg.type === "haltd:open-source" && typeof msg.file === "string") {
      const targetFile = path.isAbsolute(msg.file)
        ? msg.file
        : root
          ? path.join(root, msg.file)
          : msg.file;
      if (fs.existsSync(targetFile)) {
        const doc = await vscode.workspace.openTextDocument(vscode.Uri.file(targetFile));
        const lineIdx = Math.max(0, (typeof msg.line === "number" ? msg.line : 1) - 1);
        const colIdx = Math.max(0, (typeof msg.col === "number" ? msg.col : 1) - 1);
        const pos = new vscode.Position(lineIdx, colIdx);
        await vscode.window.showTextDocument(doc, {
          selection: new vscode.Range(pos, pos),
          preview: true,
        });
      }
      return;
    }

    if (msg.type === "haltd:pick-path" && typeof msg.requestId === "string") {
      const kind = msg.kind === "dir" || msg.kind === "manifest" ? msg.kind : "elf";
      const uris = await vscode.window.showOpenDialog({
        ...(root ? { defaultUri: vscode.Uri.file(root) } : {}),
        canSelectMany: false,
        canSelectFolders: kind === "dir",
        canSelectFiles: kind !== "dir",
        ...(kind === "elf"
          ? { filters: { "ARM Firmware ELF": ["elf", "axf"] } }
          : kind === "manifest"
            ? { filters: { "YAML Manifest": ["yaml", "yml"] } }
            : {}),
      });
      let picked = uris?.[0]?.fsPath ?? null;
      if (picked && root && kind === "elf") {
        const rel = path.relative(root, picked).replace(/\\/g, "/");
        if (rel && !rel.startsWith("..") && !path.isAbsolute(rel)) picked = rel;
      }
      void webview.postMessage({
        type: "haltd:pick-path-result",
        requestId: msg.requestId,
        path: picked,
      });
      return;
    }

    if (msg.type !== "haltd:host-action" || typeof msg.action !== "string") return;

    switch (msg.action) {
      case "openConfigureWizard":
        await vscode.commands.executeCommand("haltd.configureProject");
        void webview.postMessage({ type: "haltd:refresh" });
        break;
      case "openProbeWizard":
        await vscode.commands.executeCommand(
          "haltd.selectProbe",
          vscode.workspace.workspaceFolders?.[0],
        );
        void webview.postMessage({ type: "haltd:refresh" });
        break;
      case "openDevicePicker":
        await vscode.commands.executeCommand("haltd.selectDevice");
        void webview.postMessage({ type: "haltd:refresh" });
        break;
      case "fetchSvd":
        await vscode.commands.executeCommand("haltd.fetchSvd");
        void webview.postMessage({ type: "haltd:refresh" });
        break;
      case "buildAndReload":
        await vscode.commands.executeCommand("haltd.buildAndReload");
        break;
      case "openYaml": {
        if (!root) return;
        const which = msg.which === "local" ? "local" : "project";
        const file = path.join(root, ".haltd", which === "local" ? "local.yaml" : "project.yaml");
        if (!fs.existsSync(file)) {
          if (which === "project") {
            await vscode.commands.executeCommand("haltd.configureProject");
            return;
          }
          fs.mkdirSync(path.dirname(file), { recursive: true });
          fs.writeFileSync(file, "# Machine-local Haltd overrides (gitignored)\n", "utf8");
        }
        const doc = await vscode.workspace.openTextDocument(vscode.Uri.file(file));
        await vscode.window.showTextDocument(doc, { preview: false });
        break;
      }
      case "openServeLog": {
        const info = await deps.client.call<PathsInfo>("paths.info").catch(() => null);
        if (info?.serveLog && fs.existsSync(info.serveLog)) {
          const doc = await vscode.workspace.openTextDocument(vscode.Uri.file(info.serveLog));
          await vscode.window.showTextDocument(doc, { preview: true });
        } else {
          deps.diagnostics.outputChannel.show(true);
        }
        break;
      }
      case "copyDiagnostics": {
        const report = await deps.diagnostics.collectDiagnosticsMarkdown();
        await vscode.env.clipboard.writeText(report);
        void vscode.window.showInformationMessage(
          vscode.l10n.t("Haltd: Diagnostics copied to clipboard"),
        );
        break;
      }
      case "viewMemory":
        if (typeof msg.address === "string") {
          await openMemoryView(msg.address, typeof msg.name === "string" ? msg.name : msg.address);
        }
        break;
      case "toggleWatchpoint": {
        const session = vscode.debug.activeDebugSession;
        if (!session || session.type !== DEBUG_TYPE || typeof msg.address !== "string") {
          throw new Error("Hardware watchpoints require an active Haltd debug session");
        }
        await session.customRequest("haltd/watchpoint", {
          action: msg.access === null ? "remove" : "set",
          address: msg.address,
          size: typeof msg.size === "number" ? msg.size : 4,
          access: msg.access ?? "write",
        });
        break;
      }
      case "addToLiveWatch":
        if (typeof msg.expr === "string") await deps.onAddToLiveWatch(msg.expr);
        break;
      case "addToTimeline":
        if (Array.isArray(msg.exprs)) {
          await deps.onAddToTimeline(msg.exprs.filter((x): x is string => typeof x === "string"));
        }
        break;
      case "popOutLiveWatch":
        await deps.onPopOutLiveWatch();
        break;
      case "dockLiveWatch":
        await deps.onDockLiveWatch();
        break;
    }
  };
}
