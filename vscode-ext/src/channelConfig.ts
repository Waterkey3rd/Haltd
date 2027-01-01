/** Unified v2 channel config, executable path precedence, and LaunchOutcome formatting. */

export const DEFAULT_HTTP_PORT = 47210;
export const DAP_PORT_OFFSET = 1;

export type ChannelKind = "v2";

export interface PackageManifestMeta {
  name?: string;
  publisher?: string;
  version?: string;
  haltdChannel?: string;
  haltdHttpPort?: number;
  haltdDapPort?: number;
  haltdProtocolVersion?: number;
  haltdBuildId?: string;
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
  watchUrl: string;
  infoUrl: string;
}

export interface LaunchOutcomeShape {
  kind?: string;
  reasons?: string[];
  expectedVersion?: string;
  expectedProtocol?: number;
  expectedBuildId?: string;
  httpPort?: number;
  detail?: string;
  executable?: { path?: string; origin?: string };
  identity?: {
    version?: string;
    protocolVersion?: number;
    buildId?: string;
    channel?: string;
    pid?: number;
  };
}

/** Both development and packaged extensions require the same v2 daemon. */
export function resolveChannelConfig(meta?: PackageManifestMeta): ChannelConfig {
  const publisher = meta?.publisher ?? "WaterKeyqwq";
  const name = meta?.name ?? "haltd-embedded";
  const httpPort =
    typeof meta?.haltdHttpPort === "number" && meta.haltdHttpPort > 0
      ? meta.haltdHttpPort
      : DEFAULT_HTTP_PORT;
  const dapPort =
    typeof meta?.haltdDapPort === "number" && meta.haltdDapPort > 0
      ? meta.haltdDapPort
      : httpPort + DAP_PORT_OFFSET;
  const endpoint = ["--port", String(httpPort)];
  const dap = ["--dap-port", String(dapPort)];
  const serveEnsureArgs = [...endpoint, "serve", ...dap, "--ensure", "--json"];
  const dapArgs = [...endpoint, "dap", ...dap];

  return {
    channel: "v2",
    extensionId: `${publisher}.${name}`,
    httpPort,
    dapPort,
    projectWriteDir: ".haltd",
    serveEnsureArgs,
    dapArgs,
    timelineUrl: `http://127.0.0.1:${httpPort}/timeline`,
    rttUrl: `http://127.0.0.1:${httpPort}/rtt`,
    watchUrl: `http://127.0.0.1:${httpPort}/watch`,
    infoUrl: `http://127.0.0.1:${httpPort}/info`,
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

function parseLaunchOutcome(rawStdout: string): LaunchOutcomeShape | undefined {
  const trimmed = rawStdout.trim();
  const candidates = trimmed.startsWith("{")
    ? [trimmed, ...trimmed.split(/\r?\n/).map((line) => line.trim())]
    : trimmed.split(/\r?\n/).map((line) => line.trim());
  for (const candidate of candidates) {
    if (!candidate.startsWith("{")) continue;
    try {
      const obj = JSON.parse(candidate) as LaunchOutcomeShape;
      if (obj && typeof obj === "object" && typeof obj.kind === "string") {
        return obj;
      }
    } catch {
      // Keep scanning subsequent lines (e.g. multi-line JSON envelopes).
    }
  }
}

// The selected CLI may come from PATH or haltd.path instead of the VSIX.
export function ensuredBuildId(stdout: string): string {
  const outcome = parseLaunchOutcome(stdout);
  const build = outcome?.identity?.buildId;
  if ((outcome?.kind !== "started" && outcome?.kind !== "reused") || !build) {
    throw new Error("Missing daemon build in haltd serve --ensure result");
  }
  return build;
}

export function formatLaunchOutcomeError(rawStdout: string, fallback: string): string {
  const parsed = parseLaunchOutcome(rawStdout);
  if (!parsed) {
    return fallback;
  }
  switch (parsed.kind) {
    case "busyConflict": {
      const reasons = parsed.reasons?.join(", ") || "active session";
      const pidSuffix = parsed.identity?.pid ? ` (PID ${parsed.identity.pid})` : "";
      return `Haltd daemon on port is busy${pidSuffix} (${reasons}); refusing to terminate it. Finish or hand off the active task first.`;
    }
    case "versionIncompatible": {
      const runningVer = parsed.identity?.version ?? "unknown";
      const runningBuild = parsed.identity?.buildId ? ` [${parsed.identity.buildId}]` : "";
      const runningProto =
        typeof parsed.identity?.protocolVersion === "number"
          ? ` proto v${parsed.identity.protocolVersion}`
          : "";
      const pidSuffix = parsed.identity?.pid ? ` (PID ${parsed.identity.pid})` : "";
      const expectedVer = parsed.expectedVersion ?? "unknown";
      const expectedBuild = parsed.expectedBuildId ? ` [${parsed.expectedBuildId}]` : "";
      const expectedProto =
        typeof parsed.expectedProtocol === "number" ? ` proto v${parsed.expectedProtocol}` : "";
      return `Running Haltd daemon ${runningVer}${runningBuild}${runningProto}${pidSuffix} is incompatible with expected ${expectedVer}${expectedBuild}${expectedProto}; close other Haltd views and retry, or check haltd.path and the configured ports.`;
    }
    case "channelConflict":
      return `Port is occupied by a ${parsed.identity?.channel ?? "different"}-channel Haltd daemon; stop the old daemon and retry.`;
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
