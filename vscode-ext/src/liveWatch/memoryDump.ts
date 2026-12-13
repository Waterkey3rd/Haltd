import * as vscode from "vscode";
import { DEBUG_TYPE } from "./types";

export function formatMemoryDump(baseAddrStr: string, base64Data: string): string {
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
      if (i === 7) {
        hexParts.push("");
      }
    }
    lines.push(`0x${addr.toString(16).padStart(8, "0")}:  ${hexParts.join(" ")}   |${ascii}|`);
  }
  return lines.join("\n");
}

export async function openMemoryView(address: string, name: string): Promise<void> {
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
