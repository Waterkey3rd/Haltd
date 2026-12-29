/**
 * Thin offline ELF symbol resolver delegating directly to the Rust daemon's
 * metadata-cached `symbols.inspect` / `symbols.resolve` / `symbols.list` RPCs,
 * with single-shot CLI fallback only if the daemon cannot be reached.
 */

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

const CLI_TIMEOUT_MS = 5000;
const CLI_MAX_BUFFER = 4 * 1024 * 1024;
const DEFAULT_MAX_CHILDREN = 256;

export class OfflineSymbolError extends Error {
  constructor(
    message: string,
    readonly code?: string,
  ) {
    super(message);
    this.name = "OfflineSymbolError";
  }
}

function primaryWorkspaceRoot(): string | undefined {
  return vscode.workspace.workspaceFolders?.[0]?.uri.fsPath;
}

export class OfflineSymbolResolver {
  constructor(
    private readonly getAdapterPath: () => string,
    private readonly client?: DataClient,
  ) {}

  invalidateCache(): void {
    // Caching is owned by the Rust daemon (invalidated automatically by ELF mtime/size).
  }

  private fallbackElfPath(): string | undefined {
    const root = primaryWorkspaceRoot();
    if (!root) return undefined;
    try {
      const text = fs.readFileSync(path.join(root, ".vscode", "launch.json"), "utf8");
      const candidate = extractElfFromLaunchJson(text, root);
      return candidate && fs.existsSync(candidate) ? candidate : undefined;
    } catch {
      return undefined;
    }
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
      }
    }

    const elf = this.fallbackElfPath();
    if (!elf) {
      throw new OfflineSymbolError(
        "No ARM ELF configured in .haltd/project.yaml or workspace build outputs",
        "ELF_NOT_FOUND",
      );
    }
    return this.runSymbolsCli<InspectReply>([
      "symbols",
      elf,
      "--inspect",
      expr,
      "--depth",
      String(depth),
      "--max-children",
      String(maxChildren),
      "--json",
    ]);
  }

  async resolve(candidates: string[]): Promise<OfflineResolveReply | undefined> {
    if (candidates.length === 0) return undefined;
    const workspace = primaryWorkspaceRoot();
    if (this.client) {
      try {
        await this.client.ensureConnected();
        return await this.client.call<OfflineResolveReply>("symbols.resolve", {
          ...(workspace ? { workspace } : {}),
          candidates,
        });
      } catch (err) {
        if (err instanceof BackendRpcError) return undefined;
      }
    }

    const elf = this.fallbackElfPath();
    if (!elf) return undefined;
    try {
      return await this.runSymbolsCli<OfflineResolveReply>([
        "symbols",
        elf,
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
        const reply = await this.client.call<{ items?: OfflineListItem[] }>("symbols.list", {
          ...(workspace ? { workspace } : {}),
          ...(query.trim().length > 0 ? { filter: query.trim() } : {}),
          limit,
        });
        return reply.items ?? [];
      } catch (err) {
        if (err instanceof BackendRpcError) return [];
      }
    }
    return [];
  }

  private runSymbolsCli<T>(args: string[]): Promise<T> {
    return new Promise<T>((resolve, reject) => {
      execFile(
        this.getAdapterPath(),
        args,
        { timeout: CLI_TIMEOUT_MS, maxBuffer: CLI_MAX_BUFFER },
        (err, stdout, stderr) => {
          const text = stdout.trim();
          if (text.length > 0) {
            try {
              const parsed = JSON.parse(text) as {
                ok?: boolean;
                code?: string;
                message?: string;
              } & T;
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
              // Fall through
            }
          }
          reject(
            new OfflineSymbolError(
              stderr.trim() || err?.message || "Offline symbol command failed",
            ),
          );
        },
      );
    });
  }
}
