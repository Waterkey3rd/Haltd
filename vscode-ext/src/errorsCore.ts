import * as fs from "fs";
import * as os from "os";
import * as path from "path";
import * as vscode from "vscode";
import { DAP_PORT_OFFSET, DEFAULT_HTTP_PORT } from "./channelConfig";
import type { HaltdDiagnostic, WsCloseInfo } from "./dataClient";

export { isHaltdDiagnostic } from "./shared/protocol";

export function sanitizeValue(value: unknown, workspaceRoots: string[]): unknown {
  if (typeof value === "string") {
    let out = value;
    for (const root of workspaceRoots) {
      if (root && out.startsWith(root)) out = `<workspace>${out.slice(root.length)}`;
    }
    const home = os.homedir();
    if (home && out.startsWith(home)) out = `<home>${out.slice(home.length)}`;
    return out;
  }
  if (Array.isArray(value)) return value.map((item) => sanitizeValue(item, workspaceRoots));
  if (value && typeof value === "object") {
    const result: Record<string, unknown> = {};
    for (const [key, item] of Object.entries(value)) {
      result[key] = /token|secret|password|key|webControl/i.test(key)
        ? "<redacted>"
        : sanitizeValue(item, workspaceRoots);
    }
    return result;
  }
  return value;
}

export function findServeLogPath(): string | undefined {
  const roots = [
    process.env.HALTD_CACHE_DIR,
    ...(process.platform === "win32"
      ? [
          path.join(os.homedir(), "Documents", "haltd"),
          process.env.LOCALAPPDATA ? path.join(process.env.LOCALAPPDATA, "haltd") : undefined,
        ]
      : [
          process.env.XDG_CACHE_HOME ? path.join(process.env.XDG_CACHE_HOME, "haltd") : undefined,
          path.join(os.homedir(), ".cache", "haltd"),
        ]),
  ].filter((r): r is string => Boolean(r));
  return roots.map((r) => path.join(r, "serve.log")).find((p) => fs.existsSync(p));
}

export function readLogTail(filePath: string, maxLines: number): string | undefined {
  try {
    return fs.readFileSync(filePath, "utf8").trimEnd().split(/\r?\n/).slice(-maxLines).join("\n");
  } catch {
    return undefined;
  }
}

export function wsCloseExplanation(
  info: WsCloseInfo,
  httpPort: number = DEFAULT_HTTP_PORT,
): { cause: string; action: string } {
  if (info.code === 1006) {
    return {
      cause: vscode.l10n.t(
        "Data channel disconnected unexpectedly (code 1006{0}): daemon is not running, crashed, or port {1} is in use",
        info.error ? `: ${info.error}` : "",
        String(httpPort),
      ),
      action: vscode.l10n.t(
        "Check {0} and ensure no stale process occupies port {1}",
        "~/.cache/haltd/serve.log",
        String(httpPort),
      ),
    };
  }
  return {
    cause: vscode.l10n.t(
      "WebSocket connection closed (code {0}{1})",
      String(info.code),
      info.reason ? `: ${info.reason}` : "",
    ),
    action: vscode.l10n.t("Check the Haltd output channel and serve.log for details"),
  };
}

export function adapterExitDiagnostic(
  code: number | undefined,
  signal: string | undefined,
  adapter: string,
  httpPort: number = DEFAULT_HTTP_PORT,
  dapPort: number = httpPort + DAP_PORT_OFFSET,
): HaltdDiagnostic {
  const detail = `adapter="${adapter}", exitCode=${code ?? "null"}, signal=${signal ?? "none"}`;
  return {
    id: code === 126 || code === 127 ? 2001 : 2002,
    code: code === 126 || code === 127 ? "E_ADAPTER_EXEC" : "E_ADAPTER_EXIT",
    message: vscode.l10n.t(
      "Debug adapter exited unexpectedly (exit code {0}{1})",
      String(code ?? "null"),
      signal ? `, signal ${signal}` : "",
    ),
    detail,
    causes: [
      vscode.l10n.t(
        "Port {0}/{1} is already in use by another process",
        String(httpPort),
        String(dapPort),
      ),
    ],
    actions: [
      vscode.l10n.t(
        'Retry debugging; if it persists, inspect serve.log and run "Haltd: Collect Diagnostics"',
      ),
    ],
  };
}
