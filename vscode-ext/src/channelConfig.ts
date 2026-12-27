/** Pure channel isolation config, executable path precedence, and LaunchOutcome formatting. */

export const STABLE_HTTP_PORT = 47110;
export const PREVIEW_HTTP_PORT = 47210;
export const DAP_PORT_OFFSET = 1;

export type ChannelKind = "stable" | "preview";

export interface PackageManifestMeta {
  name?: string;
  publisher?: string;
  version?: string;
  haltdChannel?: string;
  haltdHttpPort?: number;
  haltdDapPort?: number;
}

export interface ChannelConfig {
  channel: ChannelKind;
  extensionId: string;
  httpPort: number;
  dapPort: number;
  projectWriteDir: string;
  serveEnsureArgs: string[];
  dapArgs: string[];
  timelineUrl: string;
  rttUrl: string;
}

export interface LaunchOutcomeShape {
  kind?: string;
  reasons?: string[];
  expectedVersion?: string;
  expectedProtocol?: number;
  httpPort?: number;
  detail?: string;
  executable?: { path?: string; origin?: string };
  identity?: { version?: string; channel?: string; pid?: number };
}

/** Resolve Stable vs Preview endpoints and CLI flags from the extension's package.json metadata. */
export function resolveChannelConfig(meta?: PackageManifestMeta): ChannelConfig {
  const isPreview = meta?.haltdChannel === "preview" || meta?.name === "haltd-preview";
  const channel: ChannelKind = isPreview ? "preview" : "stable";
  const publisher = meta?.publisher ?? "WaterKeyqwq";
  const name = meta?.name ?? (isPreview ? "haltd-preview" : "haltd-embedded");
  const defaultHttp = isPreview ? PREVIEW_HTTP_PORT : STABLE_HTTP_PORT;
  const httpPort =
    typeof meta?.haltdHttpPort === "number" && meta.haltdHttpPort > 0
      ? meta.haltdHttpPort
      : defaultHttp;
  const dapPort =
    typeof meta?.haltdDapPort === "number" && meta.haltdDapPort > 0
      ? meta.haltdDapPort
      : httpPort + DAP_PORT_OFFSET;

  const serveEnsureArgs = isPreview
    ? [
        "--port",
        String(httpPort),
        "serve",
        "--preview",
        "--dap-port",
        String(dapPort),
        "--ensure",
        "--json",
      ]
    : ["serve", "--ensure"];
  const dapArgs = isPreview ? ["dap", "--preview", "--dap-port", String(dapPort)] : ["dap"];

  return {
    channel,
    extensionId: `${publisher}.${name}`,
    httpPort,
    dapPort,
    projectWriteDir: isPreview ? ".haltd-preview" : ".haltd",
    serveEnsureArgs,
    dapArgs,
    timelineUrl: `http://127.0.0.1:${httpPort}/timeline`,
    rttUrl: `http://127.0.0.1:${httpPort}/rtt`,
  };
}

function joinForPlatform(platform: NodeJS.Platform, base: string, parts: string[]): string {
  const sep = platform === "win32" ? "\\" : "/";
  const trimmed = base.replace(/[/\\]+$/, "");
  return [trimmed, ...parts.map((p) => p.replace(/^[/\\]+|[/\\]+$/g, ""))]
    .filter((p) => p.length > 0)
    .join(sep);
}

/**
 * Deterministic executable resolution matching `server::launch::resolve_backend_path`:
 * explicit `haltd.path` > bundled VSIX `bin/` > `~/.cargo/bin/` > PATH fallback.
 * An explicit configured path is never silently rewritten to another candidate.
 */
export function resolveAdapterExecutable(
  platform: NodeJS.Platform,
  configuredPath: string | undefined,
  extensionPath: string,
  homeDir: string | undefined,
  exists: (candidate: string) => boolean,
): string {
  const exe = platform === "win32" ? "haltd.exe" : "haltd";
  const trimmed = configuredPath?.trim();
  if (trimmed && trimmed !== "haltd" && trimmed.toLowerCase() !== "haltd.exe") {
    return trimmed;
  }
  const bundled = joinForPlatform(platform, extensionPath, ["bin", exe]);
  if (exists(bundled)) {
    return bundled;
  }
  const home = homeDir?.trim();
  if (home) {
    const cargoBin = joinForPlatform(platform, home, [".cargo", "bin", exe]);
    if (exists(cargoBin)) {
      return cargoBin;
    }
  }
  return trimmed || exe;
}

/** Format a structured `LaunchOutcome` JSON payload into an actionable user-facing message. */
export function formatLaunchOutcomeError(rawStdout: string, fallback: string): string {
  const text = rawStdout.trim();
  if (!text.startsWith("{")) {
    return fallback;
  }
  let parsed: LaunchOutcomeShape;
  try {
    parsed = JSON.parse(text) as LaunchOutcomeShape;
  } catch {
    return fallback;
  }
  switch (parsed.kind) {
    case "busyConflict": {
      const reasons = parsed.reasons?.join(", ") || "active session";
      return `Haltd daemon on port is busy (${reasons}); refusing to terminate it. Finish or hand off the active task first.`;
    }
    case "versionIncompatible":
      return `Running Haltd daemon version ${parsed.identity?.version ?? "unknown"} is incompatible with expected ${parsed.expectedVersion ?? "unknown"}; stop the idle daemon or update haltd.path.`;
    case "channelConflict":
      return `Port is occupied by a ${parsed.identity?.channel ?? "different"}-channel Haltd daemon; preview and stable channels must remain isolated.`;
    case "wrongService":
      return `Port ${parsed.httpPort ?? ""} is occupied by another service (${parsed.detail ?? "unexpected response"}).`;
    case "missingExecutable":
      return `Configured Haltd executable was not found at ${parsed.executable?.path ?? "haltd.path"}; verify haltd.path.`;
    case "timedOut":
    case "spawnFailed":
      return parsed.detail || fallback;
    default:
      return fallback;
  }
}
