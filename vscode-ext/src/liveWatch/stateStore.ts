import * as fs from "fs";
import * as path from "path";
import * as vscode from "vscode";
import {
  ALL_OPTIONAL_COLUMNS,
  type ColumnWidths,
  DEFAULT_COLUMN_WIDTHS,
  type WatchColumnKey,
  type WatchFormat,
} from "../shared/liveWatchProtocol";
import { type InternalNode, isWatchFormat, type SavedState, type SavedWatch } from "./types";

export function configuredColumns(): WatchColumnKey[] {
  const raw = vscode.workspace.getConfiguration("haltd").get<unknown[]>("liveWatch.columns");
  if (!Array.isArray(raw)) {
    return [...ALL_OPTIONAL_COLUMNS];
  }
  return ALL_OPTIONAL_COLUMNS.filter((col) => raw.includes(col));
}

export function freshnessMs(): number {
  const ms = vscode.workspace
    .getConfiguration("haltd")
    .get<number>("liveWatch.freshnessDurationMs", 2500);
  return Number.isFinite(ms) ? Math.max(0, Math.min(10000, ms)) : 2500;
}

export function stateFile(projectWriteDir = ".haltd"): string | undefined {
  const folder = vscode.workspace.workspaceFolders?.[0];
  return folder && path.join(folder.uri.fsPath, projectWriteDir, "state.json");
}

export function readStateFile(projectWriteDir = ".haltd"): SavedState {
  const file = stateFile(projectWriteDir);
  if (!file) {
    return {};
  }
  try {
    return JSON.parse(fs.readFileSync(file, "utf8")) as SavedState;
  } catch {
    return {};
  }
}

export function loadSavedPreferences(
  formats: Map<string, WatchFormat>,
  projectWriteDir = ".haltd",
): {
  visibleColumns?: WatchColumnKey[];
  columnWidths?: ColumnWidths;
  watches: Array<{ expr: string; rateHz: number }>;
} {
  let saved = readStateFile(projectWriteDir);
  // Preview channel starts empty on first run; seed read-only from `.haltd/state.json`
  // if `.haltd-preview/state.json` does not exist yet, while never writing to `.haltd/`.
  if (
    projectWriteDir !== ".haltd" &&
    !saved.watches &&
    !saved.liveWatch &&
    !fs.existsSync(stateFile(projectWriteDir) ?? "")
  ) {
    saved = readStateFile(".haltd");
  }
  const visibleColumns = saved.liveWatch?.visibleColumns
    ? ALL_OPTIONAL_COLUMNS.filter((c) => saved.liveWatch?.visibleColumns?.includes(c))
    : undefined;
  const columnWidths = saved.liveWatch?.columnWidths
    ? {
        ...DEFAULT_COLUMN_WIDTHS,
        ...saved.liveWatch.columnWidths,
      }
    : undefined;
  if (saved.liveWatch?.formats) {
    for (const [k, v] of Object.entries(saved.liveWatch.formats)) {
      if (isWatchFormat(v)) {
        formats.set(k, v);
      }
    }
  }
  const watches: Array<{ expr: string; rateHz: number }> = [];
  for (const item of saved.watches ?? []) {
    if (item.format && isWatchFormat(item.format)) {
      formats.set(item.expr, item.format);
    }
    watches.push({ expr: item.expr, rateHz: item.rateHz ?? 5 });
  }
  return { visibleColumns, columnWidths, watches };
}

export function saveLiveWatchState(opts: {
  rootIds: number[];
  nodes: Map<number, InternalNode>;
  formats: Map<string, WatchFormat>;
  visibleColumns: WatchColumnKey[];
  columnWidths: ColumnWidths;
  projectWriteDir?: string;
}): void {
  const file = stateFile(opts.projectWriteDir);
  if (!file) {
    return;
  }
  fs.mkdirSync(path.dirname(file), { recursive: true });
  const watches: SavedWatch[] = opts.rootIds
    .map((id) => opts.nodes.get(id))
    .filter((n): n is InternalNode => Boolean(n))
    .map((n) => ({
      expr: n.info.expr,
      rateHz: n.info.rateHz,
      ...(n.format !== "default" ? { format: n.format } : {}),
    }));
  const formats: Record<string, WatchFormat> = {};
  for (const [k, v] of opts.formats.entries()) {
    if (v !== "default") {
      formats[k] = v;
    }
  }
  const payload: SavedState = {
    watches,
    liveWatch: {
      visibleColumns: opts.visibleColumns,
      columnWidths: opts.columnWidths,
      formats,
    },
  };
  fs.writeFileSync(file, JSON.stringify(payload, null, 2) + "\n");
}
