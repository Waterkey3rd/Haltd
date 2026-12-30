/**
 * 60fps Canvas2D renderer for declarative plugin annotations (`hline`, `vline`,
 * `region`, `span`) and custom `CanvasOverlayContribution` layers.
 */

import type {
  AnnotationSeverity,
  CanvasOverlayDrawContext,
  PluginAnnotation,
  UiExtensionRegistry,
} from "./registry";

let activeRegistry: UiExtensionRegistry | null = null;

export function bindCanvasExtensionRegistry(registry: UiExtensionRegistry | null): void {
  activeRegistry = registry;
}

export function getCanvasExtensionRegistry(): UiExtensionRegistry | null {
  return activeRegistry;
}

function annotationColor(
  ann: PluginAnnotation,
  theme: CanvasOverlayDrawContext["state"]["canvasTheme"],
): string {
  if (ann.color) return ann.color;
  const sev: AnnotationSeverity = ann.severity ?? "info";
  if (sev === "error") return theme.faultColor;
  if (sev === "warn") return theme.haltStroke;
  return theme.samplingColor;
}

function matchesTrack(ann: PluginAnnotation, draw: CanvasOverlayDrawContext): boolean {
  if (ann.track && ann.track !== draw.track.name) return false;
  if (ann.series && !draw.track.members.some((m) => m.name === ann.series)) return false;
  return true;
}

export function drawPluginAnnotations(
  draw: CanvasOverlayDrawContext,
  annotations: readonly PluginAnnotation[],
): void {
  if (annotations.length === 0) return;
  const { ctx, state, xMin, xMax, left, top, width, height, dpr, toX, toY, drawBadge } = draw;
  const theme = state.canvasTheme;

  for (const ann of annotations) {
    if (!matchesTrack(ann, draw)) continue;
    const color = annotationColor(ann, theme);

    if (ann.kind === "hline" && ann.yValue !== undefined) {
      const py = Math.round(toY(ann.yValue)) + 0.5;
      if (py < top || py > top + height) continue;
      ctx.save();
      ctx.strokeStyle = color;
      ctx.lineWidth = Math.max(1, dpr);
      if (ann.dashed !== false) ctx.setLineDash([5 * dpr, 3 * dpr]);
      ctx.beginPath();
      ctx.moveTo(left, py);
      ctx.lineTo(left + width, py);
      ctx.stroke();
      ctx.restore();
      if (ann.label) {
        drawBadge(ctx, left + width - 4 * dpr, py - 14 * dpr, ann.label, color, "#ffffff", "right");
      }
    } else if (ann.kind === "vline" && ann.tSec !== undefined) {
      if (ann.tSec < xMin || ann.tSec > xMax) continue;
      const px = Math.round(toX(ann.tSec)) + 0.5;
      ctx.save();
      ctx.strokeStyle = color;
      ctx.lineWidth = Math.max(1, dpr);
      if (ann.dashed) ctx.setLineDash([4 * dpr, 3 * dpr]);
      ctx.beginPath();
      ctx.moveTo(px, top);
      ctx.lineTo(px, top + height);
      ctx.stroke();
      ctx.restore();
      if (ann.label) {
        drawBadge(ctx, px, top + 18 * dpr, ann.label, color, "#ffffff", "left");
      }
    } else if (
      (ann.kind === "region" || ann.kind === "span") &&
      ann.startSec !== undefined &&
      ann.endSec !== undefined
    ) {
      const lo = Math.min(ann.startSec, ann.endSec);
      const hi = Math.max(ann.startSec, ann.endSec);
      if (hi < xMin || lo > xMax) continue;
      const x0 = toX(Math.max(lo, xMin));
      const x1 = toX(Math.min(hi, xMax));
      const w = Math.max(2 * dpr, x1 - x0);
      ctx.save();
      ctx.globalAlpha = ann.kind === "span" ? 0.18 : 0.12;
      ctx.fillStyle = color;
      ctx.fillRect(x0, top, w, height);
      if (ann.kind === "span") {
        ctx.globalAlpha = 0.9;
        ctx.fillRect(x0, top, w, Math.max(2, 2.5 * dpr));
      }
      ctx.restore();
      if (ann.label && w > 38 * dpr) {
        drawBadge(ctx, x0 + w / 2, top + 18 * dpr, ann.label, color, "#ffffff", "center");
      }
    }
  }
}

export function drawRegisteredCanvasExtensions(draw: CanvasOverlayDrawContext): void {
  const reg = activeRegistry;
  if (!reg) return;
  const anns = reg.getAnnotations();
  if (anns.length > 0) drawPluginAnnotations(draw, anns);
  for (const layer of reg.getCanvasOverlays()) {
    try {
      layer.draw(draw);
    } catch {
      // Isolate plugin overlay draw errors so waveform rendering never breaks.
    }
  }
}
