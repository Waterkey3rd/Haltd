/**
 * Pure CSV export bounds, URL builder, filename generator, and Host/Browser save bridge.
 * Declarative export UI lives in `ui/TopPopovers.tsx`.
 */

import { spanSeconds } from "./math";
import type { TimelineState } from "./state";

export type ExportRangeMode = "cursors" | "visible" | "all";

export interface CsvExportParams {
  seriesIds?: number[];
  seriesNames?: string[];
  t0?: number;
  t1?: number;
  zoh: boolean;
  relativeTime: boolean;
  runDir?: string;
}

export interface SaveExportBridgeRequest {
  kind: "csv" | "png";
  defaultFilename: string;
  params?: Record<string, unknown>;
  dataUrl?: string;
}

export interface SaveExportResult {
  ok: boolean;
  cancelled?: boolean;
  message?: string;
  path?: string;
}

export function defaultExportRangeMode(
  state: Pick<TimelineState, "cursorA" | "cursorB">,
): ExportRangeMode {
  return state.cursorA !== null && state.cursorB !== null ? "cursors" : "visible";
}

export function resolveTimeBoundsNs(
  mode: ExportRangeMode,
  state: Pick<TimelineState, "cursorA" | "cursorB" | "followLive" | "viewEnd" | "division">,
  currentTimeSec: number,
): { t0?: number; t1?: number } {
  if (mode === "cursors" && state.cursorA !== null && state.cursorB !== null) {
    return {
      t0: Math.round(Math.min(state.cursorA, state.cursorB) * 1e9),
      t1: Math.round(Math.max(state.cursorA, state.cursorB) * 1e9),
    };
  }
  if (mode === "visible") {
    const end = state.followLive ? currentTimeSec : state.viewEnd;
    return {
      t0: Math.round((end - spanSeconds(state.division)) * 1e9),
      t1: Math.round(end * 1e9),
    };
  }
  return {};
}

export function defaultExportFilename(
  activePresetName: string | null,
  ext: "csv" | "png",
  now: Date = new Date(),
): string {
  const stem =
    (activePresetName ?? "")
      .trim()
      .replace(/[^A-Za-z0-9._-]+/g, "_")
      .replace(/^_+|_+$/g, "") || "timeline";
  const p = (n: number) => String(n).padStart(2, "0");
  return `${stem}_${now.getFullYear()}${p(now.getMonth() + 1)}${p(now.getDate())}_${p(now.getHours())}${p(now.getMinutes())}${p(now.getSeconds())}.${ext}`;
}

export function buildExportCsvUrl(params: CsvExportParams, filename: string): string {
  const qs = new URLSearchParams({
    zoh: String(params.zoh),
    relativeTime: String(params.relativeTime),
  });
  if (params.seriesIds?.length) qs.set("seriesIds", params.seriesIds.join(","));
  if (params.seriesNames?.length) qs.set("seriesNames", params.seriesNames.join(","));
  if (params.t0 !== undefined) qs.set("t0", String(params.t0));
  if (params.t1 !== undefined) qs.set("t1", String(params.t1));
  if (params.runDir) qs.set("runDir", params.runDir);
  if (filename) qs.set("filename", filename);
  return `/api/export.csv?${qs.toString()}`;
}

let bridgeSeq = 1;

export async function saveExportViaHostOrBrowser(
  req: SaveExportBridgeRequest,
): Promise<SaveExportResult> {
  if (typeof window === "undefined") {
    return { ok: false, message: "browser environment unavailable" };
  }
  if (window.parent && window.parent !== window) {
    const requestId = `exp_${Date.now()}_${bridgeSeq++}`;
    return await new Promise<SaveExportResult>((resolve) => {
      const timer = window.setTimeout(() => {
        window.removeEventListener("message", onMessage);
        resolve({ ok: false, message: "save dialog timed out" });
      }, 300_000);
      const onMessage = (event: MessageEvent<unknown>) => {
        const msg = event.data as {
          type?: string;
          requestId?: string;
          ok?: boolean;
          message?: string;
          path?: string;
        } | null;
        if (msg?.type !== "haltd:save-export-result" || msg.requestId !== requestId) return;
        window.clearTimeout(timer);
        window.removeEventListener("message", onMessage);
        resolve({
          ok: Boolean(msg.ok),
          cancelled: !msg.ok && msg.message === "cancelled",
          message: msg.message,
          path: msg.path,
        });
      };
      window.addEventListener("message", onMessage);
      window.parent.postMessage(
        {
          type: "haltd:save-export",
          requestId,
          kind: req.kind,
          defaultFilename: req.defaultFilename,
          ...(req.params ? { params: req.params } : {}),
          ...(req.dataUrl ? { dataUrl: req.dataUrl } : {}),
        },
        "*",
      );
    });
  }
  const link = document.createElement("a");
  link.download = req.defaultFilename;
  if (req.kind === "png") {
    if (!req.dataUrl) return { ok: false, message: "missing PNG data" };
    link.href = req.dataUrl;
  } else {
    link.href = buildExportCsvUrl(
      (req.params ?? { zoh: false, relativeTime: true }) as unknown as CsvExportParams,
      req.defaultFilename,
    );
  }
  document.body.append(link);
  link.click();
  link.remove();
  return { ok: true, message: `Downloaded ${req.defaultFilename}` };
}
