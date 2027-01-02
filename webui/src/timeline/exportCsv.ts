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
  kind: "csv" | "png" | "gif";
  defaultFilename: string;
  params?: Record<string, unknown>;
  dataUrl?: string;
  blob?: Blob;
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
  ext: "csv" | "png" | "gif",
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

let hostCanSaveGif = false;

export function updateHostImageCapabilities(event: MessageEvent) {
  if (event.source === window.parent && event.data?.type === "haltd:vscode-theme") {
    const formats = event.data.saveImageFormats;
    hostCanSaveGif = Array.isArray(formats) && formats.includes("gif");
  }
}

function readDataUrl(blob: Blob): Promise<string> {
  return new Promise((resolve, reject) => {
    const reader = new FileReader();
    reader.onload = () => resolve(String(reader.result));
    reader.onerror = () => reject(reader.error);
    reader.readAsDataURL(blob);
  });
}

export async function saveExportViaHostOrBrowser(
  req: SaveExportBridgeRequest,
): Promise<SaveExportResult> {
  if (typeof window === "undefined") {
    return { ok: false, message: "browser environment unavailable" };
  }
  if (window.parent && window.parent !== window) {
    if (req.kind === "gif" && !hostCanSaveGif) {
      return {
        ok: false,
        message:
          "This editor host cannot save GIFs. Open Haltd in a browser or update the editor extension.",
      };
    }
    const dataUrl = req.blob ? await readDataUrl(req.blob) : req.dataUrl;
    const requestId = `exp_${Date.now()}_${bridgeSeq++}`;
    return await new Promise<SaveExportResult>((resolve) => {
      const timer = window.setTimeout(() => {
        window.removeEventListener("message", onMessage);
        resolve({ ok: false, message: "save dialog timed out" });
      }, 300_000);
      const onMessage = (event: MessageEvent<unknown>) => {
        if (event.source !== window.parent) return;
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
          ...(dataUrl ? { dataUrl } : {}),
        },
        "*",
      );
    });
  }
  const link = document.createElement("a");
  link.download = req.defaultFilename;
  const fileUrl = req.blob ? URL.createObjectURL(req.blob) : null;
  if (req.kind !== "csv") {
    const href = fileUrl ?? req.dataUrl;
    if (!href) return { ok: false, message: "missing image data" };
    link.href = href;
  } else {
    link.href = buildExportCsvUrl(
      (req.params ?? { zoh: false, relativeTime: true }) as unknown as CsvExportParams,
      req.defaultFilename,
    );
  }
  document.body.append(link);
  link.click();
  link.remove();
  if (fileUrl) window.setTimeout(() => URL.revokeObjectURL(fileUrl), 1000);
  return { ok: true, message: `Download started for ${req.defaultFilename}` };
}
