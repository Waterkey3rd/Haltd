/**
 * Thin VS Code SVD resolver delegating remote fetches to the canonical Rust
 * daemon (`svd.fetch` RPC / `haltd svd fetch` CLI) while keeping fast local
 * cache lookup via `svdCacheCore.bestSvdMatch`.
 */

import { execFile } from "node:child_process";
import { promisify } from "node:util";
import * as fs from "fs";
import * as os from "os";
import * as path from "path";
import * as vscode from "vscode";
import type { DataClient } from "./dataClient";
import { bestSvdMatch, normalizeDeviceName } from "./svdCacheCore";

const execFileAsync = promisify(execFile);

/** Mirror `crates/symbols/src/paths.rs::cache_root()`. */
export function haltdCacheRoot(): string {
  const envDir = process.env.HALTD_CACHE_DIR?.trim();
  if (envDir) return envDir;
  if (process.platform === "win32") return path.join(os.homedir(), "Documents", "haltd");
  const xdg = process.env.XDG_CACHE_HOME?.trim();
  return xdg ? path.join(xdg, "haltd") : path.join(os.homedir(), ".cache", "haltd");
}

function listSvdFiles(dir: string): Array<{ name: string; fullPath: string }> {
  try {
    return fs
      .readdirSync(dir, { withFileTypes: true })
      .filter((entry) => entry.isFile() && entry.name.toLowerCase().endsWith(".svd"))
      .map((entry) => ({ name: entry.name, fullPath: path.join(dir, entry.name) }));
  } catch {
    return [];
  }
}

export class SvdCacheManager {
  private readonly inFlight = new Map<string, Promise<string | undefined>>();
  private overrideCacheRoot: string | undefined;

  constructor(
    private readonly log: (message: string) => void = () => undefined,
    private readonly client?: DataClient,
    private readonly getAdapterPath?: () => string,
  ) {}

  setCacheRoot(dir: string | null | undefined): void {
    const trimmed = dir?.trim();
    this.overrideCacheRoot = trimmed ? trimmed : undefined;
  }

  private cacheRoot(): string {
    return this.overrideCacheRoot ?? haltdCacheRoot();
  }

  private mirrorPrefix(): string {
    return vscode.workspace.getConfiguration("haltd").get<string>("svd.mirrorPrefix", "");
  }

  autoDownloadEnabled(): boolean {
    return vscode.workspace.getConfiguration("haltd").get<boolean>("svd.autoDownload", true);
  }

  findLocal(device: string): string | undefined {
    const searchDirs = [
      path.join(this.cacheRoot(), "svd", "files"),
      path.join(this.cacheRoot(), "svd"),
    ];
    for (const dir of searchDirs) {
      const hit = bestSvdMatch(device, listSvdFiles(dir));
      if (hit) return hit.fullPath;
    }
    return undefined;
  }

  async ensureForDevice(
    device: string,
    options?: { forceRefresh?: boolean; manufacturer?: string },
  ): Promise<string | undefined> {
    if (!options?.forceRefresh) {
      const local = this.findLocal(device);
      if (local) return local;
    }
    const key = `${normalizeDeviceName(device)}:${options?.forceRefresh ? "refresh" : "cached"}`;
    const existing = this.inFlight.get(key);
    if (existing) return existing;
    const task = this.fetchViaBackend(device, options).finally(() => this.inFlight.delete(key));
    this.inFlight.set(key, task);
    return task;
  }

  private async fetchViaBackend(
    device: string,
    options?: { forceRefresh?: boolean; manufacturer?: string },
  ): Promise<string | undefined> {
    const force = Boolean(options?.forceRefresh);
    const mirrorPrefix = this.mirrorPrefix();

    if (this.client?.connected) {
      try {
        const reply = await this.client.call<{ ok?: boolean; path?: string | null }>("svd.fetch", {
          device,
          ...(options?.manufacturer ? { manufacturer: options.manufacturer } : {}),
          ...(mirrorPrefix ? { mirrorPrefix } : {}),
          forceRefresh: force,
        });
        if (reply.ok && reply.path && fs.existsSync(reply.path)) {
          this.log(`Cached SVD via haltd RPC -> ${reply.path}`);
          return reply.path;
        }
      } catch {
        // Fall through to CLI
      }
    }

    if (this.getAdapterPath) {
      try {
        const args = ["svd", "fetch", device, "--json"];
        if (options?.manufacturer) args.push("--manufacturer", options.manufacturer);
        if (mirrorPrefix) args.push("--mirror", mirrorPrefix);
        if (force) args.push("--force");
        const { stdout } = await execFileAsync(this.getAdapterPath(), args, { timeout: 20_000 });
        const reply = JSON.parse(stdout) as { ok?: boolean; path?: string | null };
        if (reply.ok && reply.path && fs.existsSync(reply.path)) {
          this.log(`Cached SVD via haltd CLI -> ${reply.path}`);
          return reply.path;
        }
      } catch {
        // Unavailable
      }
    }

    this.log(`No official SVD file could be fetched for ${device}`);
    return undefined;
  }
}
