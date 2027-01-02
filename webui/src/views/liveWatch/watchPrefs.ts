import {
  ALL_OPTIONAL_COLUMNS,
  type ColumnWidths,
  DEFAULT_COLUMN_WIDTHS,
  type WatchColumnKey,
  type WatchFormat,
} from "../../shared/liveWatchProtocol";

export interface SavedPrefs {
  columns: WatchColumnKey[];
  widths: ColumnWidths;
  formats: Record<string, WatchFormat>;
  watches: Array<{ expr: string; rateHz: number }>;
}

export const prefsKey = (ws: string | null) => `haltd.watch.prefs.v2:${ws?.trim() || "default"}`;

export function loadPrefs(ws: string | null): SavedPrefs {
  for (const key of [prefsKey(ws), "haltd.watch.prefs.v1"]) {
    try {
      const p = JSON.parse(localStorage.getItem(key) || "null") as Partial<SavedPrefs> | null;
      if (!p) continue;
      return {
        columns: Array.isArray(p.columns) ? p.columns : [...ALL_OPTIONAL_COLUMNS],
        widths: { ...DEFAULT_COLUMN_WIDTHS, ...p.widths },
        formats: p.formats && typeof p.formats === "object" ? p.formats : {},
        watches: Array.isArray(p.watches)
          ? p.watches.filter((w) => typeof w?.expr === "string" && w.expr.trim())
          : [],
      };
    } catch {}
  }
  return {
    columns: [...ALL_OPTIONAL_COLUMNS],
    widths: { ...DEFAULT_COLUMN_WIDTHS },
    formats: {},
    watches: [],
  };
}
