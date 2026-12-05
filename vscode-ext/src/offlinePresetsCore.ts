export interface PresetSignal {
  kind: "expr" | "rtt";
  expr: string;
  mode: string;
  group: string | null;
  color: string | null;
  hidden: boolean;
}

export interface PresetTrack {
  autoY: boolean;
  yMin: number | null;
  yMax: number | null;
  heightPx: number | null;
  collapsed: boolean;
}

export interface TimelinePreset {
  name: string;
  updatedAt: string;
  rateHz: number | null;
  division: number | null;
  splitLanes: boolean;
  showBands: boolean;
  signals: PresetSignal[];
  tracks: Record<string, PresetTrack>;
}

export interface TimelinePresetFile {
  version: number;
  activePreset: string | null;
  presets: TimelinePreset[];
}

export interface AppendSignalsResult {
  file: TimelinePresetFile;
  presetName: string;
  added: string[];
  skipped: string[];
}

const PRESETS_VERSION = 1;

function createEmptyPreset(name: string, nowIso: string): TimelinePreset {
  return {
    name,
    updatedAt: nowIso,
    rateHz: null,
    division: null,
    splitLanes: false,
    showBands: true,
    signals: [],
    tracks: {},
  };
}

export function parsePresetFile(raw: string | undefined): TimelinePresetFile {
  if (!raw || raw.trim().length === 0) {
    return {
      version: PRESETS_VERSION,
      activePreset: null,
      presets: [],
    };
  }
  const parsed = JSON.parse(raw) as Partial<TimelinePresetFile>;
  return {
    version: typeof parsed.version === "number" ? parsed.version : PRESETS_VERSION,
    activePreset: typeof parsed.activePreset === "string" ? parsed.activePreset : null,
    presets: Array.isArray(parsed.presets)
      ? parsed.presets.map((p) => ({
          name: String(p.name ?? "default"),
          updatedAt: typeof p.updatedAt === "string" ? p.updatedAt : "",
          rateHz: typeof p.rateHz === "number" ? p.rateHz : null,
          division: typeof p.division === "number" ? p.division : null,
          splitLanes: Boolean(p.splitLanes),
          showBands: p.showBands === undefined ? true : Boolean(p.showBands),
          signals: Array.isArray(p.signals) ? p.signals : [],
          tracks: p.tracks && typeof p.tracks === "object" ? p.tracks : {},
        }))
      : [],
  };
}

function findTargetPresetIndex(file: TimelinePresetFile): number {
  if (file.activePreset) {
    const idx = file.presets.findIndex((p) => p.name === file.activePreset);
    if (idx >= 0) {
      return idx;
    }
  }
  return file.presets.length > 0 ? 0 : -1;
}

export function listActivePresetSignals(file: TimelinePresetFile): {
  presetName: string | null;
  signals: PresetSignal[];
} {
  const idx = findTargetPresetIndex(file);
  if (idx < 0) {
    return { presetName: file.activePreset, signals: [] };
  }
  const preset = file.presets[idx];
  return { presetName: preset.name, signals: [...preset.signals] };
}

export function appendSignalsToActivePreset(
  file: TimelinePresetFile,
  exprs: ReadonlyArray<string>,
  nowIso = new Date().toISOString(),
): AppendSignalsResult {
  const cloned: TimelinePresetFile = {
    version: file.version || PRESETS_VERSION,
    activePreset: file.activePreset,
    presets: file.presets.map((p) => ({
      ...p,
      signals: [...p.signals],
      tracks: { ...p.tracks },
    })),
  };

  let idx = findTargetPresetIndex(cloned);
  if (idx < 0) {
    const presetName = cloned.activePreset?.trim() || "default";
    cloned.presets.push(createEmptyPreset(presetName, nowIso));
    cloned.activePreset = presetName;
    idx = 0;
  }

  const target = cloned.presets[idx];
  cloned.activePreset = target.name;
  const existing = new Set(target.signals.filter((s) => s.kind === "expr").map((s) => s.expr));
  const added: string[] = [];
  const skipped: string[] = [];

  for (const raw of exprs) {
    const expr = raw.trim();
    if (!expr) {
      continue;
    }
    if (existing.has(expr)) {
      skipped.push(expr);
      continue;
    }
    existing.add(expr);
    added.push(expr);
    target.signals.push({
      kind: "expr",
      expr,
      mode: "hss",
      group: null,
      color: null,
      hidden: false,
    });
  }

  if (added.length > 0) {
    target.updatedAt = nowIso;
  }

  return {
    file: cloned,
    presetName: target.name,
    added,
    skipped,
  };
}

export function removeSignalFromActivePreset(
  file: TimelinePresetFile,
  expr: string,
  nowIso = new Date().toISOString(),
): { file: TimelinePresetFile; removed: boolean; presetName: string | null } {
  const cloned: TimelinePresetFile = {
    version: file.version || PRESETS_VERSION,
    activePreset: file.activePreset,
    presets: file.presets.map((p) => ({
      ...p,
      signals: [...p.signals],
      tracks: { ...p.tracks },
    })),
  };

  const idx = findTargetPresetIndex(cloned);
  if (idx < 0) {
    return { file: cloned, removed: false, presetName: cloned.activePreset };
  }

  const target = cloned.presets[idx];
  const before = target.signals.length;
  target.signals = target.signals.filter((s) => !(s.kind === "expr" && s.expr === expr));
  const removed = target.signals.length !== before;
  if (removed) {
    target.updatedAt = nowIso;
  }
  return { file: cloned, removed, presetName: target.name };
}
