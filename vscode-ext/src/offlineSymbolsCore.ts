import * as path from "path";
import { stripJsonComments } from "./projectSetupCore";
import type { WatchScalarKind } from "./shared/liveWatchProtocol";

export interface InspectNode {
  name: string;
  expr: string;
  type: string;
  address: string | null;
  rawAddress: number | null;
  size: number | null;
  bitRange: string | null;
  scalarKind: WatchScalarKind | null;
  expandable: boolean;
  plottable: boolean;
  derefRequiresTarget: boolean;
  children: InspectNode[];
}

export interface InspectLeaf {
  expr: string;
  type: string;
  address: string;
  rawAddress: number;
  size: number;
  bitRange: string | null;
  scalarKind: WatchScalarKind;
}

export interface InspectReply {
  ok: true;
  elf: string;
  node: InspectNode;
  leaves: InspectLeaf[];
}

export interface OfflineResolveReply {
  ok: true;
  resolved: string;
  matched: boolean;
  address: string | null;
  type: string | null;
}

export interface OfflineListItem {
  name: string;
  type: string;
  address: string;
}

export interface LocalPinInput {
  name: string;
  evaluateName?: string | null;
  type: string;
  memoryReference?: string | null;
  resolvedStatic?: string | null;
}

export interface LocalPinResult {
  expr: string;
  isStackPin: boolean;
  warning?: string;
}

interface LaunchConfiguration {
  type?: unknown;
  elf?: unknown;
}

interface ParsedLaunchJson {
  configurations?: LaunchConfiguration[];
}

/**
 * Extract and resolve the ELF path from `.vscode/launch.json` (first `type === "haltd"` entry).
 * Returns `undefined` when missing or invalid JSONC.
 */
export function extractElfFromLaunchJson(
  launchJsonContent: string,
  workspaceRoot: string,
): string | undefined {
  let parsed: ParsedLaunchJson;
  try {
    parsed = JSON.parse(stripJsonComments(launchJsonContent)) as ParsedLaunchJson;
  } catch {
    return undefined;
  }
  if (!Array.isArray(parsed?.configurations)) {
    return undefined;
  }
  const haltdCfg = parsed.configurations.find(
    (cfg) =>
      cfg &&
      typeof cfg === "object" &&
      cfg.type === "haltd" &&
      typeof cfg.elf === "string" &&
      cfg.elf.trim().length > 0,
  );
  if (!haltdCfg || typeof haltdCfg.elf !== "string") {
    return undefined;
  }
  const raw = haltdCfg.elf.trim();
  const expanded = raw.replace(/\$\{workspaceFolder\}/g, workspaceRoot);
  return path.isAbsolute(expanded)
    ? path.normalize(expanded)
    : path.resolve(workspaceRoot, expanded);
}

/**
 * Build an expression suitable for pinning a local variable to Live Watch.
 * Static storage symbols stay symbolic; stack locals fall back to `*(T*)0xADDR` with a warning.
 */
export function buildLocalPinExpression(input: LocalPinInput): LocalPinResult | null {
  const staticExpr = input.resolvedStatic?.trim();
  if (staticExpr) {
    return {
      expr: staticExpr,
      isStackPin: false,
    };
  }

  const memRef = input.memoryReference?.trim();
  const typeName = input.type.trim();
  if (memRef && /^0x[0-9a-f]+$/i.test(memRef) && typeName.length > 0) {
    return {
      expr: `*(${typeName}*)${memRef}`,
      isStackPin: true,
      warning: "Pinned to stack address — valid only while this stack frame is active",
    };
  }

  return null;
}
