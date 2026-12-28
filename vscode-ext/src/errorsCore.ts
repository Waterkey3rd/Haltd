import * as fs from "fs";
import * as os from "os";
import * as path from "path";
import * as vscode from "vscode";
import { type ChannelKind, DAP_PORT_OFFSET, STABLE_HTTP_PORT } from "./channelConfig";
import type { HaltdDiagnostic, WsCloseInfo } from "./dataClient";

export function isHaltdDiagnostic(value: unknown): value is HaltdDiagnostic {
  if (!value || typeof value !== "object") {
    return false;
  }
  const obj = value as Partial<HaltdDiagnostic>;
  return (
    typeof obj.code === "string" &&
    typeof obj.message === "string" &&
    Array.isArray(obj.causes) &&
    Array.isArray(obj.actions)
  );
}

export function sanitizeValue(value: unknown, workspaceRoots: string[]): unknown {
  if (typeof value === "string") {
    let out = value;
    for (const root of workspaceRoots) {
      if (root && out.startsWith(root)) {
        out = `<workspace>${out.slice(root.length)}`;
      }
    }
    const home = os.homedir();
    if (home && out.startsWith(home)) {
      out = `<home>${out.slice(home.length)}`;
    }
    return out;
  }
  if (Array.isArray(value)) {
    return value.map((item) => sanitizeValue(item, workspaceRoots));
  }
  if (value && typeof value === "object") {
    const result: Record<string, unknown> = {};
    for (const [key, item] of Object.entries(value)) {
      if (/token|secret|password|key/i.test(key)) {
        result[key] = "<redacted>";
      } else {
        result[key] = sanitizeValue(item, workspaceRoots);
      }
    }
    return result;
  }
  return value;
}

export function findServeLogPath(channel: ChannelKind = "stable"): string | undefined {
  const candidates: string[] = [];
  const subdirs = channel === "preview" ? ["preview", ""] : ["", "stable"];
  const pushRoot = (root: string) => {
    for (const sub of subdirs) {
      candidates.push(sub ? path.join(root, sub, "serve.log") : path.join(root, "serve.log"));
    }
  };
  if (process.env.HALTD_CACHE_DIR) {
    pushRoot(process.env.HALTD_CACHE_DIR);
  }
  if (process.platform === "win32") {
    pushRoot(path.join(os.homedir(), "Documents", "haltd"));
    if (process.env.LOCALAPPDATA) {
      pushRoot(path.join(process.env.LOCALAPPDATA, "haltd"));
    }
  } else {
    const xdg = process.env.XDG_CACHE_HOME;
    if (xdg) {
      pushRoot(path.join(xdg, "haltd"));
    }
    pushRoot(path.join(os.homedir(), ".cache", "haltd"));
  }
  return candidates.find((candidate) => fs.existsSync(candidate));
}

export function readLogTail(filePath: string, maxLines: number): string | undefined {
  try {
    const raw = fs.readFileSync(filePath, "utf8");
    const lines = raw.trimEnd().split(/\r?\n/);
    return lines.slice(-maxLines).join("\n");
  } catch {
    return undefined;
  }
}

export function parseSemverFromOutput(output: string): string | undefined {
  const match = output.match(/(\d+\.\d+\.\d+(?:[-+][^\s]+)?)/);
  return match?.[1];
}

export function wsCloseExplanation(
  info: WsCloseInfo,
  httpPort: number = STABLE_HTTP_PORT,
  channel: ChannelKind = "stable",
): { cause: string; action: string } {
  if (info.code === 1006) {
    const errDetail = info.error ? `: ${info.error}` : "";
    const logHint =
      channel === "preview" ? "~/.cache/haltd/preview/serve.log" : "~/.cache/haltd/serve.log";
    return {
      cause: vscode.l10n.t(
        "Data channel disconnected unexpectedly (code 1006{0}): daemon is not running, crashed, or port {1} is in use",
        errDetail,
        String(httpPort),
      ),
      action: vscode.l10n.t(
        "Check {0} and ensure no stale process occupies port {1}",
        logHint,
        String(httpPort),
      ),
    };
  }
  const reasonSuffix = info.reason ? `: ${info.reason}` : "";
  if (info.code === 1000 || info.code === 1001) {
    return {
      cause: vscode.l10n.t(
        "Backend daemon closed the connection (code {0}{1})",
        String(info.code),
        reasonSuffix,
      ),
      action: vscode.l10n.t(
        "The extension will reconnect automatically if a session is still active",
      ),
    };
  }
  return {
    cause: vscode.l10n.t(
      "WebSocket connection closed (code {0}{1})",
      String(info.code),
      reasonSuffix,
    ),
    action: vscode.l10n.t("Check the Haltd output channel and serve.log for details"),
  };
}

export function adapterExitDiagnostic(
  code: number | undefined,
  signal: string | undefined,
  adapter: string,
  httpPort: number = STABLE_HTTP_PORT,
  dapPort: number = httpPort + DAP_PORT_OFFSET,
): HaltdDiagnostic {
  const detail = `adapter="${adapter}", exitCode=${code ?? "null"}, signal=${signal ?? "none"}`;
  if (code === 126) {
    return {
      id: 2001,
      code: "E_ADAPTER_EXEC",
      message: vscode.l10n.t("Debug adapter cannot be executed (exit code 126)"),
      detail,
      causes: [
        vscode.l10n.t("The haltd executable is missing execute permission (+x)"),
        vscode.l10n.t("The mount point has noexec or execution was blocked by OS policy"),
      ],
      actions: [
        vscode.l10n.t("Run chmod +x on {0} or verify file permissions and haltd.path", adapter),
      ],
    };
  }
  if (code === 127) {
    return {
      id: 2001,
      code: "E_ADAPTER_EXEC",
      message: vscode.l10n.t("Debug adapter binary or shared library not found (exit code 127)"),
      detail,
      causes: [
        vscode.l10n.t('Executable "{0}" was not found', adapter),
        vscode.l10n.t("Required system shared libraries are missing at startup"),
      ],
      actions: [
        vscode.l10n.t("Check haltd.path, extension installation integrity, or ~/.cargo/bin/haltd"),
      ],
    };
  }
  if (code === 101 || signal === "SIGABRT" || signal === "SIGSEGV") {
    return {
      id: 2099,
      code: "E_ADAPTER_CRASH",
      message: vscode.l10n.t("Debug adapter crashed ({0})", signal ?? `exit ${String(code)}`),
      detail,
      causes: [vscode.l10n.t("haltd panicked or crashed inside native J-Link library calls")],
      actions: [
        vscode.l10n.t('Run "Haltd: Collect Diagnostics" to inspect serve.log and report the issue'),
      ],
    };
  }
  return {
    id: 2002,
    code: "E_ADAPTER_EXIT",
    message: vscode.l10n.t(
      "Debug adapter exited unexpectedly (exit code {0}{1})",
      String(code ?? "null"),
      signal ? `, signal ${signal}` : "",
    ),
    detail,
    causes: [
      vscode.l10n.t("Daemon startup timed out or another haltd version replaced it"),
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
