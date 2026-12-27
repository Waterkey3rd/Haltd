import { execFile } from "child_process";
import * as fs from "fs";
import * as path from "path";
import * as vscode from "vscode";
import { BackendRpcError, type DataClient } from "./dataClient";
import {
  extractElfFromLaunchJson,
  type InspectReply,
  type OfflineListItem,
  type OfflineResolveReply,
} from "./offlineSymbolsCore";
import type { ProjectSummary } from "./shared/protocol";

const CLI_TIMEOUT_MS = 5000;
const CLI_MAX_BUFFER = 4 * 1024 * 1024;
const DEFAULT_MAX_CHILDREN = 256;

interface CliErrorEnvelope {
  ok?: boolean;
  code?: string;
  message?: string;
}

export class OfflineSymbolError extends Error {
  constructor(
    message: string,
    readonly code?: string,
  ) {
    super(message);
    this.name = "OfflineSymbolError";
  }
}

function readOptionalText(filePath: string): string | undefined {
  try {
    return fs.readFileSync(filePath, "utf8");
  } catch {
    return undefined;
  }
}

function primaryWorkspaceRoot(): string | undefined {
  return vscode.workspace.workspaceFolders?.[0]?.uri.fsPath;
}

/**
 * Resolves ELF symbols offline via the daemon's cached `symbols.*` RPCs,
 * falling back to `<adapter> symbols <elf> ... --json` only if the daemon is unreachable.
 */
export class OfflineSymbolResolver {
  private readonly inspectCache = new Map<string, InspectReply>();
  private lastCacheElfStamp: string | undefined;

  constructor(
    private readonly getAdapterPath: () => string,
    private readonly client?: DataClient,
  ) {}

  invalidateCache(): void {
    this.inspectCache.clear();
    this.lastCacheElfStamp = undefined;
  }

  /** Locate the active workspace's ELF via daemon `project.discover`, with local fallback. */
  async resolveElfPath(): Promise<{ elfPath: string; mtimeMs: number } | undefined> {
    const folders = vscode.workspace.workspaceFolders;
    if (!folders || folders.length === 0) {
      return undefined;
    }

    if (this.client) {
      try {
        await this.client.ensureConnected();
        const summary = await this.client.call<ProjectSummary>("project.discover", {
          dir: folders[0].uri.fsPath,
        });
        if (summary.elf && summary.elfExists && fs.existsSync(summary.elf)) {
          return { elfPath: summary.elf, mtimeMs: fs.statSync(summary.elf).mtimeMs };
        }
      } catch {
        // Fall back to local inspection below when daemon cannot be reached
      }
    }

    for (const folder of folders) {
      const root = folder.uri.fsPath;
      try {
        const summary = await this.runSymbolsCli<ProjectSummary>([
          "project",
          "--dir",
          root,
          "--json",
        ]);
        if (summary.elf && summary.elfExists && fs.existsSync(summary.elf)) {
          return { elfPath: summary.elf, mtimeMs: fs.statSync(summary.elf).mtimeMs };
        }
      } catch {
        // Fall back to launch.json below if CLI is unavailable
      }
      const launchText = readOptionalText(path.join(root, ".vscode", "launch.json"));
      if (launchText) {
        const fromLaunch = extractElfFromLaunchJson(launchText, root);
        if (fromLaunch && fs.existsSync(fromLaunch)) {
          return { elfPath: fromLaunch, mtimeMs: fs.statSync(fromLaunch).mtimeMs };
        }
      }
    }
    return undefined;
  }

  async inspect(
    expr: string,
    depth = 1,
    maxChildren = DEFAULT_MAX_CHILDREN,
  ): Promise<InspectReply> {
    const workspace = primaryWorkspaceRoot();
    if (this.client) {
      try {
        await this.client.ensureConnected();
        return await this.client.call<InspectReply>("symbols.inspect", {
          ...(workspace ? { workspace } : {}),
          expr,
          depth,
          maxChildren,
        });
      } catch (err) {
        if (err instanceof BackendRpcError) {
          throw new OfflineSymbolError(err.message, err.haltd?.code);
        }
        // Daemon unreachable: fall back to direct CLI below
      }
    }

    const resolved = await this.resolveElfPath();
    if (!resolved) {
      throw new OfflineSymbolError(
        "No ARM ELF configured in .haltd/project.yaml or workspace build outputs",
        "ELF_NOT_FOUND",
      );
    }

    const elfStamp = `${resolved.elfPath}:${resolved.mtimeMs}`;
    if (this.lastCacheElfStamp !== elfStamp) {
      this.inspectCache.clear();
      this.lastCacheElfStamp = elfStamp;
    }

    const cacheKey = `${depth}:${maxChildren}:${expr}`;
    const cached = this.inspectCache.get(cacheKey);
    if (cached) {
      return cached;
    }

    const reply = await this.runSymbolsCli<InspectReply>([
      "symbols",
      resolved.elfPath,
      "--inspect",
      expr,
      "--depth",
      String(depth),
      "--max-children",
      String(maxChildren),
      "--json",
    ]);
    this.inspectCache.set(cacheKey, reply);
    return reply;
  }

  async resolve(candidates: string[]): Promise<OfflineResolveReply | undefined> {
    if (candidates.length === 0) {
      return undefined;
    }
    const workspace = primaryWorkspaceRoot();
    if (this.client) {
      try {
        await this.client.ensureConnected();
        return await this.client.call<OfflineResolveReply>("symbols.resolve", {
          ...(workspace ? { workspace } : {}),
          candidates,
        });
      } catch (err) {
        if (err instanceof BackendRpcError) {
          return undefined;
        }
      }
    }

    const resolved = await this.resolveElfPath();
    if (!resolved) {
      return undefined;
    }
    try {
      return await this.runSymbolsCli<OfflineResolveReply>([
        "symbols",
        resolved.elfPath,
        "--resolve",
        ...candidates,
        "--json",
      ]);
    } catch {
      return undefined;
    }
  }

  async list(query: string, limit = 40): Promise<OfflineListItem[]> {
    const workspace = primaryWorkspaceRoot();
    if (this.client) {
      try {
        await this.client.ensureConnected();
        const reply = await this.client.call<{ ok?: boolean; items?: OfflineListItem[] }>(
          "symbols.list",
          {
            ...(workspace ? { workspace } : {}),
            ...(query.trim().length > 0 ? { filter: query.trim() } : {}),
            limit,
          },
        );
        return reply.items ?? [];
      } catch (err) {
        if (err instanceof BackendRpcError) {
          return [];
        }
      }
    }

    const resolved = await this.resolveElfPath();
    if (!resolved) {
      return [];
    }
    try {
      const reply = await this.runSymbolsCli<{ ok: boolean; items?: OfflineListItem[] }>([
        "symbols",
        resolved.elfPath,
        "--list",
        ...(query.trim().length > 0 ? ["--filter", query.trim()] : []),
        "--limit",
        String(limit),
        "--json",
      ]);
      return reply.items ?? [];
    } catch {
      return [];
    }
  }

  private runSymbolsCli<T>(args: string[]): Promise<T> {
    const exe = this.getAdapterPath();
    return new Promise<T>((resolve, reject) => {
      execFile(
        exe,
        args,
        { timeout: CLI_TIMEOUT_MS, maxBuffer: CLI_MAX_BUFFER },
        (err, stdout, stderr) => {
          const text = stdout.trim();
          if (text.length > 0) {
            try {
              const parsed = JSON.parse(text) as CliErrorEnvelope & T;
              if (parsed && typeof parsed === "object" && parsed.ok === false) {
                reject(
                  new OfflineSymbolError(
                    parsed.message ?? "Offline symbol command failed",
                    parsed.code,
                  ),
                );
                return;
              }
              if (!err) {
                resolve(parsed);
                return;
              }
            } catch {
              // Fall through to generic CLI error handling
            }
          }
          if (err) {
            const fallbackMsg = stderr.trim() || err.message || "Offline symbol command failed";
            reject(new OfflineSymbolError(fallbackMsg));
            return;
          }
          reject(new OfflineSymbolError("Empty response from haltd symbols command"));
        },
      );
    });
  }
}
