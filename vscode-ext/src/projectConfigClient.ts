import { execFile } from "node:child_process";
import { promisify } from "node:util";
import type { DataClient } from "./dataClient";
import type { HaltdLocalPatch, HaltdProjectPatch } from "./projectConfigCore";
import type { ProjectSummary } from "./shared/protocol";

const execFileAsync = promisify(execFile);
const CLI_TIMEOUT_MS = 12_000;
const CLI_MAX_BUFFER = 4 * 1024 * 1024;

export interface WorkspacePatchResult {
  ok: boolean;
  changed: boolean;
  wroteFile: "project" | "local" | "both" | null;
  projectYaml: string | null;
  localYaml: string | null;
  updatedFields: string[];
  previousProjectContent: string | null;
  previousLocalContent: string | null;
}

export interface ProbeSelectResult {
  ok: boolean;
  applied: boolean;
  changed: boolean;
  kind: string;
  selector: string;
  clearDll: boolean;
  localYaml: string;
  localHash: string;
  previousLocalContent: string | null;
}

export interface OfflineInspectReply {
  node: { expr: string; plottable: boolean; derefRequiresTarget?: boolean };
  leaves: Array<{ expr: string }>;
}

async function execCliJson<T>(executable: string, args: string[], cwd: string): Promise<T> {
  try {
    const { stdout } = await execFileAsync(executable, [...args, "--json"], {
      cwd,
      timeout: CLI_TIMEOUT_MS,
      maxBuffer: CLI_MAX_BUFFER,
    });
    return JSON.parse(stdout) as T;
  } catch (err) {
    const stdout = (err as { stdout?: string }).stdout?.trim();
    if (stdout) {
      try {
        const parsed = JSON.parse(stdout) as { message?: string };
        if (parsed.message) throw new Error(parsed.message);
      } catch (inner) {
        if (inner instanceof Error && inner.message && !(inner instanceof SyntaxError)) throw inner;
      }
    }
    throw err;
  }
}

export async function discoverWorkspaceProject(
  root: string,
  client: DataClient | undefined,
  getAdapterPath: () => string,
): Promise<ProjectSummary | null> {
  if (client?.connected) {
    try {
      return await client.call<ProjectSummary>("project.discover", { dir: root });
    } catch {
      // Fall through to CLI
    }
  }
  try {
    return await execCliJson<ProjectSummary>(getAdapterPath(), ["project", "--dir", root], root);
  } catch {
    return null;
  }
}

export async function patchWorkspaceProject(
  root: string,
  payload: { project?: HaltdProjectPatch; local?: HaltdLocalPatch },
  client: DataClient | undefined,
  getAdapterPath: () => string,
): Promise<WorkspacePatchResult> {
  if (client?.connected) {
    return client.call<WorkspacePatchResult>("project.patch", { dir: root, ...payload });
  }
  return execCliJson<WorkspacePatchResult>(
    getAdapterPath(),
    ["project", "set", "--dir", root, "--patch-json", JSON.stringify(payload)],
    root,
  );
}

export async function selectWorkspaceProbe(
  root: string,
  opts: { kind: string; selector?: string; dryRun?: boolean; expectedHash?: string },
  client: DataClient | undefined,
  getAdapterPath: () => string,
): Promise<ProbeSelectResult> {
  const selector = opts.kind === "auto" ? "" : (opts.selector ?? "");
  if (client?.connected) {
    return client.call<ProbeSelectResult>("probe.select", {
      dir: root,
      kind: opts.kind,
      selector,
      dryRun: Boolean(opts.dryRun),
      ...(opts.expectedHash ? { expectedHash: opts.expectedHash } : {}),
    });
  }
  const args = ["probe", "select", "--dir", root];
  if (opts.kind === "auto") args.push("--auto");
  else args.push("--kind", opts.kind, "--selector", selector);
  if (opts.dryRun) args.push("--dry-run");
  if (opts.expectedHash) args.push("--expected-hash", opts.expectedHash);
  return execCliJson<ProbeSelectResult>(getAdapterPath(), args, root);
}

export async function resolveOfflineSymbols(
  client: DataClient,
  workspace: string | undefined,
  candidates: string[],
): Promise<{ resolved: string; matched: boolean } | undefined> {
  if (candidates.length === 0) return undefined;
  try {
    await client.ensureConnected();
    return await client.call<{ resolved: string; matched: boolean }>("symbols.resolve", {
      ...(workspace ? { workspace } : {}),
      candidates,
    });
  } catch {
    return undefined;
  }
}

export async function inspectOfflineSymbol(
  client: DataClient,
  workspace: string | undefined,
  expr: string,
  depth = 2,
): Promise<OfflineInspectReply> {
  await client.ensureConnected();
  return client.call<OfflineInspectReply>("symbols.inspect", {
    ...(workspace ? { workspace } : {}),
    expr,
    depth,
    maxChildren: 256,
  });
}
