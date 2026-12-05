import * as fs from "fs";
import * as path from "path";
import * as vscode from "vscode";
import {
  appendSignalsToActivePreset,
  listActivePresetSignals,
  parsePresetFile,
  removeSignalFromActivePreset,
  type AppendSignalsResult,
  type PresetSignal,
  type TimelinePreset,
  type TimelinePresetFile,
} from "./offlinePresetsCore";

const HALTD_DIR = ".haltd";
const PRESETS_FILENAME = "timeline-presets.json";

/** Reads and atomically updates `<workspace>/.haltd/timeline-presets.json` while offline. */
export class OfflinePresetStore {
  private presetsPath(): string | undefined {
    const root = vscode.workspace.workspaceFolders?.[0]?.uri.fsPath;
    if (!root) {
      return undefined;
    }
    return path.join(root, HALTD_DIR, PRESETS_FILENAME);
  }

  readFile(): TimelinePresetFile {
    const targetPath = this.presetsPath();
    if (!targetPath || !fs.existsSync(targetPath)) {
      return parsePresetFile(undefined);
    }
    try {
      const content = fs.readFileSync(targetPath, "utf8");
      return parsePresetFile(content);
    } catch {
      return parsePresetFile(undefined);
    }
  }

  activePreset(): TimelinePreset | undefined {
    const file = this.readFile();
    if (file.activePreset) {
      const exact = file.presets.find((p) => p.name === file.activePreset);
      if (exact) {
        return exact;
      }
    }
    return file.presets[0];
  }

  listSignals(): { presetName: string | null; signals: PresetSignal[] } {
    return listActivePresetSignals(this.readFile());
  }

  appendSignals(exprs: ReadonlyArray<string>): AppendSignalsResult {
    const targetPath = this.presetsPath();
    if (!targetPath) {
      throw new Error("Open a workspace folder before queuing Timeline signals offline");
    }
    const current = this.readFile();
    const res = appendSignalsToActivePreset(current, exprs);
    this.writeAtomic(targetPath, res.file);
    return res;
  }

  removeSignal(expr: string): { removed: boolean; presetName: string | null } {
    const targetPath = this.presetsPath();
    if (!targetPath) {
      return { removed: false, presetName: null };
    }
    const current = this.readFile();
    const res = removeSignalFromActivePreset(current, expr);
    if (res.removed) {
      this.writeAtomic(targetPath, res.file);
    }
    return { removed: res.removed, presetName: res.presetName };
  }

  private writeAtomic(targetPath: string, file: TimelinePresetFile): void {
    const dir = path.dirname(targetPath);
    fs.mkdirSync(dir, { recursive: true });
    const tmpPath = path.join(dir, `${PRESETS_FILENAME}.tmp-${process.pid}-${Date.now()}`);
    fs.writeFileSync(tmpPath, `${JSON.stringify(file, null, 2)}\n`, "utf8");
    fs.renameSync(tmpPath, targetPath);
  }
}
