/**
 * Pure Timeline toolbar formatting, rate-preset generation, follow helper,
 * and PNG canvas snapshot composer. Declarative toolbar UI lives in `ui/TopBar.tsx`.
 */

import { t } from "../i18n";
import { defaultExportFilename, saveExportViaHostOrBrowser } from "./exportCsv";
import { FOLLOW_LAG_S } from "./math";
import { nowSeconds, type TimelineState } from "./state";

export interface RateReply {
  rateHz: number;
  maxHz: number;
}

const RATE_PRESETS_HZ = [
  100_000, 50_000, 20_000, 10_000, 6_250, 5_000, 2_500, 2_000, 1_000, 500, 200, 100, 50, 20, 10,
] as const;

export function stopFollowing(state: TimelineState, onFollowChanged?: () => void): void {
  if (state.followLive) state.viewEnd = nowSeconds(state) - FOLLOW_LAG_S;
  state.followLive = false;
  state.clockPll.reset();
  onFollowChanged?.();
}

export function formatRateHz(hz: number): string {
  if (hz <= 0) return t("tl.sample.off");
  if (hz >= 1000) {
    const khz = hz / 1000;
    return `${Number.isInteger(khz) ? khz : Number(khz.toFixed(2))} kHz`;
  }
  return `${hz} Hz`;
}

export function buildRateOptions(
  maxHz: number,
  currentHz: number,
): Array<{ value: number; label: string }> {
  const cap = Math.max(1, Math.floor(maxHz || 1000));
  const values = new Set<number>(RATE_PRESETS_HZ.filter((hz) => hz <= cap));
  values.add(cap);
  if (currentHz > 0) values.add(currentHz);
  return [
    { value: 0, label: t("tl.sample.off") },
    ...[...values].sort((a, b) => b - a).map((value) => ({ value, label: formatRateHz(value) })),
  ];
}

export function formatRecordLabel(elapsedSec: number): string {
  const total = Math.max(0, Math.floor(elapsedSec));
  return `${String(Math.floor(total / 60)).padStart(2, "0")}:${String(total % 60).padStart(2, "0")}`;
}

export function exportPngSnapshot(
  state: TimelineState,
  connectionLabel: string,
  measureLabel: string,
  onStatus: (text: string) => void,
): void {
  const active = state.tracks.filter((g) => !(state.groupYScales.get(g.name)?.collapsed ?? false));
  if (active.length === 0) {
    onStatus(t("tl.snapshot.empty"));
    return;
  }
  const dpr = devicePixelRatio || 1;
  const pad = Math.round(16 * dpr);
  const headerH = Math.round(36 * dpr);
  const titleH = Math.round(22 * dpr);
  const gap = Math.round(8 * dpr);
  const width = Math.max(...active.map((g) => g.plot.ctx.canvas.width)) + pad * 2;
  const height =
    headerH + active.reduce((s, g) => s + g.plot.ctx.canvas.height + titleH + gap, 0) + pad * 2;

  const out = Object.assign(document.createElement("canvas"), { width, height });
  const ctx = out.getContext("2d");
  if (!ctx) return;

  ctx.fillStyle = state.canvasTheme.bg;
  ctx.fillRect(0, 0, width, height);
  ctx.fillStyle = state.canvasTheme.axisStroke;
  ctx.font = `bold ${Math.round(13 * dpr)}px system-ui, sans-serif`;
  ctx.fillText(
    `Haltd Timeline — ${connectionLabel || "Haltd Timeline"}   ${measureLabel}`,
    pad,
    pad + Math.round(16 * dpr),
  );

  let y = pad + headerH;
  for (const g of active) {
    ctx.fillStyle = state.canvasTheme.axisStroke;
    ctx.font = `600 ${Math.round(11 * dpr)}px ui-monospace, monospace`;
    ctx.fillText(
      `${g.name}: ${g.members.map((m) => m.name).join(", ")}`,
      pad,
      y + Math.round(14 * dpr),
    );
    y += titleH;
    ctx.drawImage(g.plot.ctx.canvas, pad, y);
    ctx.drawImage(g.overlayCanvas, pad, y);
    y += g.plot.ctx.canvas.height + gap;
  }

  const filename = defaultExportFilename(state.activePresetName, "png");
  onStatus(t("tl.snapshot.saving", { filename }));
  void saveExportViaHostOrBrowser({
    kind: "png",
    defaultFilename: filename,
    dataUrl: out.toDataURL("image/png"),
  }).then((res) => {
    onStatus(
      res.cancelled
        ? t("tl.snapshot.cancelled")
        : res.ok
          ? (res.message ?? t("tl.snapshot.saved", { filename }))
          : t("tl.snapshot.failed", { error: res.message ?? t("tl.export.unknownError") }),
    );
  });
}
