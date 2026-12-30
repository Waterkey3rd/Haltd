/**
 * Thin VS Code SVD client delegating cache lookup and remote fetches directly to
 * the canonical Rust daemon (`svd.resolve` / `svd.fetch` RPC or `haltd svd fetch`).
 */

import { execFile } from "node:child_process";
import { promisify } from "node:util";
import * as fs from "fs";
import * as vscode from "vscode";
import type { DataClient } from "./dataClient";

const execFileAsync = promisify(execFile);

export class SvdCacheManager {
  private readonly inFlight = new Map<string, Promise<string | undefined>>();

  constructor(
    private readonly log: (message: string) => void = () => undefined,
    private readonly client?: DataClient,
    private readonly getAdapterPath?: () => string,
  ) {}

  private mirrorPrefix(): string {
    return vscode.workspace.getConfiguration("haltd").get<string>("svd.mirrorPrefix", "");
  }

  autoDownloadEnabled(): boolean {
    return vscode.workspace.getConfiguration("haltd").get<boolean>("svd.autoDownload", true);
  }

  async resolveLocal(device: string): Promise<string | undefined> {
    if (!this.client?.connected) return undefined;
    try {
      const reply = await this.client.call<{ status?: string; path?: string | null }>(
        "svd.resolve",
        { device },
      );
      return reply.path && fs.existsSync(reply.path) ? reply.path : undefined;
    } catch {
      return undefined;
    }
  }

  async ensureForDevice(
    device: string,
    options?: { forceRefresh?: boolean; manufacturer?: string },
  ): Promise<string | undefined> {
    if (!options?.forceRefresh) {
      const local = await this.resolveLocal(device);
      if (local) return local;
    }
    const key = `${device.trim().toUpperCase()}:${options?.forceRefresh ? "refresh" : "cached"}`;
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
