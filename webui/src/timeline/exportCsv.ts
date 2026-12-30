import { t } from "../i18n";
import { byId, hideIds, onOutsideClick } from "./dom";
import { spanSeconds } from "./math";
import { isSeriesVisible, nowSeconds, type TimelineState } from "./state";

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

export class ExportUiController {
  constructor(
    private readonly state: TimelineState,
    private readonly callbacks: {
      zoomToRange?: (tA: number, tB: number) => void;
      setMeasureText: (text: string) => void;
    },
  ) {
    this.wireDom();
  }

  closePopover(): void {
    hideIds("export-popover");
  }

  openPopover(preferredRange?: ExportRangeMode): void {
    const pop = byId("export-popover");
    const btn = byId("export");
    if (!pop || !btn) return;
    hideIds("preset-popover", "events-popover");
    const rect = btn.getBoundingClientRect();
    Object.assign(pop.style, {
      left: `${Math.max(8, Math.min(rect.right - 340, window.innerWidth - 350))}px`,
      top: `${rect.bottom + 4}px`,
      right: "auto",
      bottom: "auto",
    });
    pop.hidden = false;

    const hasCursors = this.state.cursorA !== null && this.state.cursorB !== null;
    const chosen: ExportRangeMode =
      preferredRange === "cursors" && hasCursors
        ? "cursors"
        : preferredRange && preferredRange !== "cursors"
          ? preferredRange
          : defaultExportRangeMode(this.state);

    const rCursors = byId<HTMLInputElement>("exp-range-cursors");
    if (rCursors) rCursors.disabled = !hasCursors;
    const cursorMeta = byId("exp-cursors-meta");
    if (cursorMeta) {
      cursorMeta.textContent =
        hasCursors && this.state.cursorA !== null && this.state.cursorB !== null
          ? `(${Math.abs(this.state.cursorB - this.state.cursorA).toFixed(3)} s)`
          : t("tl.export.placeAB");
    }
    const visibleMeta = byId("exp-visible-meta");
    if (visibleMeta) visibleMeta.textContent = `(${spanSeconds(this.state.division).toFixed(3)} s)`;
    const radio = document.querySelector<HTMLInputElement>(
      `input[name="exp-range"][value="${chosen}"]`,
    );
    if (radio) radio.checked = true;

    const visibleCount = this.state.series.filter((s) => isSeriesVisible(this.state, s)).length;
    const visibleOnly = byId<HTMLInputElement>("exp-visible-only");
    if (visibleOnly) visibleOnly.checked = visibleCount > 0;
    const alignZoh = byId<HTMLInputElement>("exp-align-zoh");
    const alignSparse = byId<HTMLInputElement>("exp-align-sparse");
    if (alignZoh && alignSparse) {
      alignZoh.checked = visibleCount > 1;
      alignSparse.checked = visibleCount <= 1;
    }
    const relTime = byId<HTMLInputElement>("exp-relative-time");
    if (relTime) relTime.checked = true;
    const fileInput = byId<HTMLInputElement>("exp-filename");
    if (fileInput) {
      fileInput.value = defaultExportFilename(this.state.activePresetName, "csv");
      fileInput.focus();
      fileInput.select();
    }
  }

  private async submitExport(): Promise<void> {
    const mode =
      (document.querySelector<HTMLInputElement>('input[name="exp-range"]:checked')?.value as
        | ExportRangeMode
        | undefined) ?? "visible";
    const visibleOnly = byId<HTMLInputElement>("exp-visible-only")?.checked ?? true;
    const zoh = byId<HTMLInputElement>("exp-align-zoh")?.checked ?? false;
    const relativeTime = byId<HTMLInputElement>("exp-relative-time")?.checked ?? true;
    const rawName =
      byId<HTMLInputElement>("exp-filename")?.value.trim() ||
      defaultExportFilename(this.state.activePresetName, "csv");
    const filename = rawName.endsWith(".csv") ? rawName : `${rawName}.csv`;

    const selected = visibleOnly
      ? this.state.series.filter((s) => isSeriesVisible(this.state, s))
      : this.state.series;
    if (selected.length === 0) return this.callbacks.setMeasureText(t("tl.export.noSignals"));

    const bounds = resolveTimeBoundsNs(mode, this.state, nowSeconds(this.state));
    const params: Record<string, unknown> = {
      zoh,
      relativeTime,
      seriesIds: selected.map((s) => s.seriesId),
      ...bounds,
    };
    this.closePopover();
    this.callbacks.setMeasureText(t("tl.export.preparing", { filename }));
    const res = await saveExportViaHostOrBrowser({
      kind: "csv",
      defaultFilename: filename,
      params,
    });
    this.callbacks.setMeasureText(
      res.cancelled
        ? t("tl.export.cancelled")
        : res.ok
          ? (res.message ?? t("tl.export.done", { filename }))
          : t("tl.export.failed", { error: res.message ?? t("tl.export.unknownError") }),
    );
  }

  private wireDom(): void {
    const pop = byId("export-popover");
    byId("export")?.addEventListener("click", () => {
      if (pop && !pop.hidden) this.closePopover();
      else this.openPopover();
    });
    byId("export-close")?.addEventListener("click", () => this.closePopover());
    byId<HTMLFormElement>("export-form")?.addEventListener("submit", (event) => {
      event.preventDefault();
      void this.submitExport();
    });
    onOutsideClick("export-popover", ["export"], () => this.closePopover());
  }
}
