import type { DerivedSpanView } from "./derivedView";
import type { TimelineState } from "./state";

/** Paint derived operator highlight spans directly onto a main Timeline track overlay canvas. */
export function drawDerivedSpansOverlay(
  context: CanvasRenderingContext2D,
  state: TimelineState,
  min: number,
  max: number,
  top: number,
  height: number,
  dpr: number,
  toX: (t: number) => number,
  drawBadge: (
    ctx: CanvasRenderingContext2D,
    x: number,
    y: number,
    text: string,
    bg: string,
    fg: string,
  ) => void,
): void {
  const spans = state.derivedOverlay?.spans;
  if (!spans || spans.length === 0) return;
  const theme = state.canvasTheme;
  for (const sp of spans) {
    if (sp.endSec < min || sp.startSec > max) continue;
    const x0 = toX(Math.max(sp.startSec, min));
    const x1 = toX(Math.min(sp.endSec, max));
    const w = Math.max(3 * dpr, x1 - x0);
    const accent =
      sp.severity === "error"
        ? theme.faultColor
        : sp.severity === "warn"
          ? theme.haltStroke
          : theme.samplingColor;
    context.save();
    context.globalAlpha = 0.16;
    context.fillStyle = accent;
    context.fillRect(x0, top, w, height);
    context.globalAlpha = 0.92;
    context.fillRect(x0, top, w, Math.max(2, 2.5 * dpr));
    context.restore();
    if (w > 46 * dpr) {
      drawBadge(context, x0 + w / 2, top + 18 * dpr, sp.label, accent, "#ffffff");
    }
  }
}

/** Match the top annotation strip in CSS pixels, including zero-width markers.
 * Later spans are painted last and therefore win hit testing. */
export function spanAt(
  spans: readonly DerivedSpanView[] | undefined,
  x: number,
  y: number,
  width: number,
  toX: (sec: number) => number,
): DerivedSpanView | undefined {
  if (!spans || y < 0 || y > 26 || x < 0 || x > width) return;
  for (let i = spans.length - 1; i >= 0; i--) {
    const span = spans[i];
    const left = toX(span.startSec);
    const right = toX(span.endSec);
    if (right < 0 || left > width) continue;
    if (x >= left && x <= Math.max(left + 3, right)) return span;
  }
}
