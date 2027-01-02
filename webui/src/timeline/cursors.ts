import {
  EVENT_DISCONNECTED,
  EVENT_FAULT,
  EVENT_HALTED,
  EVENT_RELOAD,
  EVENT_RESET,
  EVENT_RESUMED,
  type SeriesInfo,
} from "../client";
import { drawRegisteredCanvasExtensions } from "./extensions/pluginAnnotations";
import {
  divisionLabels,
  divisionSplits,
  formatFrequency,
  formatOzoneDelta,
  formatOzoneTime,
  formatSeconds,
  formatSpacedNumber,
  pxToTime,
  spanSeconds,
  timeToPx,
} from "./math";
import { drawDerivedSpansOverlay } from "./spanRenderer";
import {
  colorOf,
  isSeriesVisible,
  nowSeconds,
  type TimelineState,
  type TrackRow,
  valueAt,
  Y_AXIS_SIZE,
} from "./state";

const monoCharWidthCache = new Map<string, number>();

function measureMonoWidth(ctx: CanvasRenderingContext2D, font: string, text: string): number {
  for (let i = 0; i < text.length; i++) {
    if (text.charCodeAt(i) > 127) return ctx.measureText(text).width;
  }
  let charW = monoCharWidthCache.get(font);
  if (charW === undefined) {
    charW = ctx.measureText("0000000000").width / 10;
    monoCharWidthCache.set(font, charW);
  }
  return charW * text.length;
}

export function eventKindInfo(
  state: TimelineState,
  kind: number,
): { label: string; cls: string; color: string } {
  const t = state.canvasTheme;
  switch (kind) {
    case EVENT_HALTED:
      return { label: "HALT", cls: "halt", color: t.haltStroke };
    case EVENT_RESUMED:
      return { label: "RESUME", cls: "reload", color: t.samplingColor };
    case EVENT_RESET:
      return { label: "RESET", cls: "reset", color: t.resetColor };
    case EVENT_RELOAD:
      return { label: "RELOAD", cls: "reload", color: t.reloadColor };
    case EVENT_FAULT:
      return { label: "FAULT", cls: "fault", color: t.faultColor };
    case EVENT_DISCONNECTED:
      return { label: "DISCONN", cls: "fault", color: t.faultColor };
    default:
      return { label: "CFG", cls: "reload", color: t.samplingColor };
  }
}

function paintBadge(
  dpr: number,
  ctx: CanvasRenderingContext2D,
  x: number,
  y: number,
  text: string,
  bgColor: string,
  textColor: string,
  align: "center" | "left" | "right" = "center",
): void {
  const font = `600 ${Math.round(10 * dpr)}px ui-monospace, monospace`;
  ctx.save();
  ctx.font = font;
  const padX = 4 * dpr;
  const w = measureMonoWidth(ctx, font, text) + padX * 2;
  const h = 15 * dpr;
  const bx = align === "left" ? x + 2 * dpr : align === "right" ? x - w - 2 * dpr : x - w / 2;
  ctx.fillStyle = bgColor;
  ctx.beginPath();
  ctx.roundRect(bx, y, w, h, 3 * dpr);
  ctx.fill();
  ctx.fillStyle = textColor;
  ctx.textBaseline = "middle";
  ctx.textAlign = "left";
  ctx.fillText(text, bx + padX, y + h / 2);
  ctx.restore();
}

function drawMinorTicks(
  ctx: CanvasRenderingContext2D,
  division: number,
  tStart: number,
  tEnd: number,
  yTop: number,
  tickLen: number,
  strokeStyle: string,
  dpr: number,
  toX: (t: number) => number,
  minX = -Infinity,
  maxX = Infinity,
): void {
  if (division <= 0 || tEnd <= tStart) return;
  const minorStep = division / 5;
  const firstMinor = Math.ceil((tStart - minorStep * 1e-6) / minorStep);
  ctx.strokeStyle = strokeStyle;
  ctx.lineWidth = Math.max(1, dpr * 0.75);
  ctx.beginPath();
  for (let i = 0; i < 600; i++) {
    const mt = (firstMinor + i) * minorStep;
    if (mt > tEnd + minorStep * 1e-6) break;
    const mx = Math.round(toX(mt)) + 0.5;
    if (mx < minX || mx > maxX) continue;
    ctx.moveTo(mx, yTop);
    ctx.lineTo(mx, yTop + tickLen);
  }
  ctx.stroke();
}

function drawOzoneHeaderBox(
  ctx: CanvasRenderingContext2D,
  x: number,
  hoverTime: number,
  refTime: number | null,
  state: TimelineState,
  plotRight: number,
  plotTop: number,
): number {
  const dpr = devicePixelRatio || 1;
  const theme = state.canvasTheme;
  const font = `600 ${Math.round(10.5 * dpr)}px ui-monospace, monospace`;
  const lines = [
    `Time   ${formatOzoneTime(hoverTime)}`,
    ...(refTime !== null ? [`Cursor ${formatOzoneDelta(hoverTime - refTime)}`] : []),
  ];
  ctx.save();
  ctx.font = font;
  const padX = 6 * dpr;
  const padY = 4 * dpr;
  const lineH = 14 * dpr;
  const maxTextW = Math.max(...lines.map((line) => measureMonoWidth(ctx, font, line)));
  const boxW = maxTextW + padX * 2;
  const boxH = lines.length * lineH + padY * 2 - 2 * dpr;
  const bx = x + 6 * dpr + boxW > plotRight ? Math.max(0, x - 6 * dpr - boxW) : x + 6 * dpr;
  const by = plotTop + 3 * dpr;

  ctx.fillStyle = theme.hoverBoxBg;
  ctx.strokeStyle = theme.hoverBoxBorder;
  ctx.lineWidth = Math.max(1, dpr * 0.9);
  ctx.beginPath();
  ctx.roundRect(bx, by, boxW, boxH, 3 * dpr);
  ctx.fill();
  ctx.stroke();

  ctx.fillStyle = theme.hoverBoxText;
  ctx.textBaseline = "middle";
  ctx.textAlign = "left";
  for (let i = 0; i < lines.length; i++) {
    ctx.fillText(lines[i], bx + padX, by + padY + lineH * (i + 0.5) - dpr);
  }
  ctx.restore();
  return by + boxH;
}

function drawValueBoxes(
  ctx: CanvasRenderingContext2D,
  x: number,
  visibleMembers: SeriesInfo[],
  t: number,
  state: TimelineState,
  toY: (value: number) => number,
  plotLeft: number,
  plotTop: number,
  plotWidth: number,
  plotHeight: number,
  dpr: number,
  dotColorOverride?: string,
  avoidTopY = plotTop,
): void {
  const theme = state.canvasTheme;
  const plotBottom = plotTop + plotHeight;
  const plotRight = plotLeft + plotWidth;
  const boxH = 14 * dpr;
  const minGap = 16 * dpr;
  const items: Array<{ py: number; boxY: number; text: string; color: string }> = [];

  for (const member of visibleMembers) {
    const v = valueAt(state, member, t);
    if (v === null) continue;
    const py = toY(v);
    if (py < plotTop || py > plotBottom) continue;
    const color = colorOf(state, member);
    ctx.fillStyle = dotColorOverride ?? color;
    ctx.beginPath();
    ctx.arc(x, py, 3 * dpr, 0, Math.PI * 2);
    ctx.fill();
    items.push({ py, boxY: py, text: formatSpacedNumber(v, 5), color });
  }
  if (items.length === 0) return;

  items.sort((a, b) => a.py - b.py);
  const pushDown = (startFloor: number) => {
    for (let i = 0; i < items.length; i++) {
      const floor = i === 0 ? startFloor : items[i - 1].boxY + minGap;
      if (items[i].boxY < floor) items[i].boxY = floor;
    }
  };
  const maxCenterY = plotBottom - boxH / 2 - 2 * dpr;
  const hardFloor = plotTop + boxH / 2 + 2 * dpr;
  pushDown(Math.max(hardFloor, avoidTopY + boxH / 2 + 3 * dpr));
  if (items[items.length - 1].boxY > maxCenterY) {
    items[items.length - 1].boxY = maxCenterY;
    for (let i = items.length - 2; i >= 0; i--) {
      if (items[i].boxY > items[i + 1].boxY - minGap) items[i].boxY = items[i + 1].boxY - minGap;
    }
    if (items[0].boxY < hardFloor) pushDown(hardFloor);
  }

  const font = `600 ${Math.round(10 * dpr)}px ui-monospace, monospace`;
  ctx.save();
  ctx.font = font;
  ctx.lineWidth = Math.max(1, dpr * 0.9);
  ctx.textBaseline = "middle";
  ctx.textAlign = "left";
  for (const item of items) {
    const boxW = measureMonoWidth(ctx, font, item.text) + 17 * dpr;
    const bx = x + 7 * dpr + boxW > plotRight ? x - 7 * dpr - boxW : x + 7 * dpr;
    const by = Math.max(
      plotTop + 2 * dpr,
      Math.min(plotBottom - boxH - 2 * dpr, item.boxY - boxH / 2),
    );
    ctx.fillStyle = theme.hoverBoxBg;
    ctx.strokeStyle = item.color;
    ctx.beginPath();
    ctx.roundRect(bx, by, boxW, boxH, 2.5 * dpr);
    ctx.fill();
    ctx.stroke();
    ctx.fillStyle = item.color;
    ctx.beginPath();
    ctx.arc(bx + 5 * dpr, by + boxH / 2, 2.3 * dpr, 0, Math.PI * 2);
    ctx.fill();
    ctx.fillStyle = theme.hoverBoxText;
    ctx.fillText(item.text, bx + 10 * dpr, by + boxH / 2);
  }
  ctx.restore();
}

function syncOverlayCanvasSize(track: TrackRow): CanvasRenderingContext2D | null {
  const { width: w, height: h } = track.plot.ctx.canvas;
  if (w <= 0 || h <= 0) return null;
  const overlay = track.overlayCanvas;
  if (overlay.width !== w || overlay.height !== h) {
    overlay.width = w;
    overlay.height = h;
  }
  const cssW = `${track.plot.width}px`;
  const cssH = `${track.plot.height}px`;
  if (overlay.style.width !== cssW) overlay.style.width = cssW;
  if (overlay.style.height !== cssH) overlay.style.height = cssH;
  return overlay.getContext("2d");
}

export function drawTrackOverlay(state: TimelineState, track: TrackRow): void {
  const context = syncOverlayCanvasSize(track);
  if (!context) return;
  context.clearRect(0, 0, track.overlayCanvas.width, track.overlayCanvas.height);

  const plot = track.plot;
  const { left, top, width, height } = plot.bbox;
  if (width <= 0 || height <= 0) return;

  const min = plot.scales.x.min ?? 0;
  const max = plot.scales.x.max ?? 0;
  const dpr = plot.dpr;
  const drawBadge = paintBadge.bind(null, dpr);
  const theme = state.canvasTheme;
  const toX = (v: number) => plot.valToPos(v, "x", true);
  const toY = (v: number) => plot.valToPos(v, "y", true);

  context.save();
  context.beginPath();
  context.rect(left, top, width, height);
  context.clip();

  drawMinorTicks(context, state.division, min, max, top, 3.5 * dpr, theme.tickStroke, dpr, toX);

  for (const halt of state.halts) {
    const end = halt.to ?? max;
    if (end < min || halt.from > max) continue;
    const x0 = toX(Math.max(halt.from, min));
    const w = Math.max(1, toX(Math.min(end, max)) - x0);
    context.fillStyle = theme.haltFill;
    context.fillRect(x0, top, w, height);
    context.fillStyle = theme.haltStroke;
    context.fillRect(x0, top, w, Math.max(2, 2 * dpr));
    if (w > 54 * dpr) {
      drawBadge(
        context,
        x0 + w / 2,
        top + 4 * dpr,
        `HALT ${formatSeconds((halt.to ?? nowSeconds(state)) - halt.from)}`,
        theme.haltStroke,
        "#ffffff",
      );
    }
  }

  drawDerivedSpansOverlay(context, state, min, max, top, height, dpr, toX, drawBadge);
  drawRegisteredCanvasExtensions({
    ctx: context,
    state,
    track,
    xMin: min,
    xMax: max,
    left,
    top,
    width,
    height,
    dpr,
    toX,
    toY,
    drawBadge,
  });

  if (state.boxSelect?.groupName === track.name) {
    const bx0 = Math.min(state.boxSelect.x0, state.boxSelect.x1);
    const bw = Math.abs(state.boxSelect.x1 - state.boxSelect.x0);
    context.fillStyle = theme.selectionFill;
    context.fillRect(bx0, top, bw, height);
    context.strokeStyle = theme.selectionStroke;
    context.lineWidth = dpr;
    context.strokeRect(bx0 + 0.5, top + 0.5, bw, height - 1);
  }

  if (state.cursorA !== null && state.cursorB !== null) {
    const cMin = Math.min(state.cursorA, state.cursorB);
    const cMax = Math.max(state.cursorA, state.cursorB);
    if (cMax >= min && cMin <= max) {
      const x0 = toX(Math.max(cMin, min));
      context.fillStyle = theme.cursorSpanFill;
      context.fillRect(x0, top, toX(Math.min(cMax, max)) - x0, height);
    }
  }

  context.lineWidth = dpr;
  const vline = (value: number, style: string, dash: number[] = []) => {
    if (value < min || value > max) return null;
    const x = Math.round(toX(value)) + 0.5;
    context.save();
    context.strokeStyle = style;
    if (dash.length > 0) context.setLineDash(dash);
    context.beginPath();
    context.moveTo(x, top);
    context.lineTo(x, top + height);
    context.stroke();
    context.restore();
    return x;
  };

  for (const marker of state.markers) {
    const info = eventKindInfo(state, marker.kind);
    const x = vline(marker.t, info.color, marker.kind !== EVENT_FAULT ? [4 * dpr, 3 * dpr] : []);
    if (x !== null)
      drawBadge(context, x, top + 3 * dpr, info.label, info.color, theme.badgeText, "left");
  }

  const visibleMembers = track.members.filter((m) => isSeriesVisible(state, m));

  if (state.sampleCursor !== null) {
    const xs = vline(state.sampleCursor, theme.sampleCursor, [6 * dpr, 3 * dpr]);
    if (xs !== null) {
      drawBadge(context, xs, top + 2 * dpr, "S", theme.sampleCursor, "#111315", "center");
      drawValueBoxes(
        context,
        xs,
        visibleMembers,
        state.sampleCursor,
        state,
        toY,
        left,
        top,
        width,
        height,
        dpr,
        theme.sampleCursor,
      );
    }
  }

  for (const pin of state.pins) {
    const xp = vline(pin.t, theme.pinColor);
    if (xp !== null) {
      drawBadge(context, xp, top + 2 * dpr, pin.label, theme.pinColor, "#ffffff", "center");
      drawValueBoxes(
        context,
        xp,
        visibleMembers,
        pin.t,
        state,
        toY,
        left,
        top,
        width,
        height,
        dpr,
        theme.pinColor,
      );
    }
  }

  if (state.hoverRelX !== null && width > 0 && max > min) {
    const clampedRelX = Math.max(0, Math.min(width / dpr, state.hoverRelX));
    const hoverT = pxToTime(clampedRelX, width / dpr, min, max);
    state.hoverTime = hoverT;
    const hx = Math.round(left + clampedRelX * dpr) + 0.5;

    context.save();
    context.strokeStyle = theme.crosshair;
    context.lineWidth = Math.max(1, dpr * 0.85);
    context.beginPath();
    context.moveTo(hx, top);
    context.lineTo(hx, top + height);
    context.stroke();
    context.restore();

    const showHeader =
      state.hoverTrack === track.name || (state.hoverTrack === null && state.tracks[0] === track);
    const avoidTopY = showHeader
      ? drawOzoneHeaderBox(
          context,
          hx,
          hoverT,
          state.sampleCursor ?? state.cursorA,
          state,
          left + width,
          top,
        )
      : top;
    drawValueBoxes(
      context,
      hx,
      visibleMembers,
      hoverT,
      state,
      toY,
      left,
      top,
      width,
      height,
      dpr,
      undefined,
      avoidTopY,
    );
  }

  const drawMeasureCursor = (
    tVal: number | null,
    color: string,
    label: string,
    align: "left" | "right",
  ) => {
    if (tVal === null) return;
    const cx = vline(tVal, color);
    if (cx === null) return;
    drawBadge(context, cx, top + 2 * dpr, label, color, "#ffffff", align);
    context.fillStyle = color;
    for (const member of visibleMembers) {
      const v = valueAt(state, member, tVal);
      if (v === null) continue;
      const py = toY(v);
      if (py >= top && py <= top + height) {
        context.beginPath();
        context.arc(cx, py, 3.5 * dpr, 0, Math.PI * 2);
        context.fill();
      }
    }
  };
  drawMeasureCursor(state.cursorA, theme.cursorA, "A", "right");
  drawMeasureCursor(state.cursorB, theme.cursorB, "B", "left");

  if (
    state.cursorA !== null &&
    state.cursorB !== null &&
    state.cursorA >= min &&
    state.cursorB >= min &&
    state.cursorA <= max &&
    state.cursorB <= max &&
    Math.abs(toX(state.cursorB) - toX(state.cursorA)) > 75 * dpr
  ) {
    const dt = state.cursorB - state.cursorA;
    drawBadge(
      context,
      (toX(state.cursorA) + toX(state.cursorB)) / 2,
      top + 2 * dpr,
      `Δt ${formatSeconds(dt)} (${formatFrequency(dt)})`,
      theme.cursorA,
      "#ffffff",
    );
  }
  context.restore();
}

export interface SharedAxisMetrics {
  leftPx: number;
  plotWidthPx: number;
  tStart: number;
  tEnd: number;
}

let cachedAxisCssW = 0;
let cachedAxisCssH = 0;

export function invalidateAxisSizeCache(): void {
  cachedAxisCssW = 0;
  cachedAxisCssH = 0;
}

export function getSharedAxisMetrics(
  canvasWidthCss: number,
  state: TimelineState,
): SharedAxisMetrics {
  const firstPlot = state.tracks[0]?.plot;
  const dpr = firstPlot?.dpr ?? (devicePixelRatio || 1);
  const leftPx = firstPlot ? firstPlot.bbox.left / dpr : Y_AXIS_SIZE;
  const plotWidthPx = firstPlot
    ? Math.max(10, firstPlot.bbox.width / dpr)
    : Math.max(10, canvasWidthCss - leftPx);
  const plotMin = firstPlot?.scales.x.min;
  const plotMax = firstPlot?.scales.x.max;
  const validPlot = plotMin !== undefined && plotMax !== undefined && plotMax > plotMin;
  const tEnd = validPlot
    ? plotMax
    : state.lastColumns
      ? state.lastColumns.result.t1 / 1e9
      : state.followLive
        ? nowSeconds(state) - 0.04
        : state.viewEnd;
  const tStart = validPlot
    ? plotMin
    : state.lastColumns
      ? state.lastColumns.result.t0 / 1e9
      : tEnd - spanSeconds(state.division);
  return { leftPx, plotWidthPx, tStart, tEnd };
}

export function drawSharedAxis(canvas: HTMLCanvasElement, state: TimelineState): void {
  if (cachedAxisCssW <= 0 || cachedAxisCssH <= 0) {
    const rect = canvas.getBoundingClientRect();
    cachedAxisCssW = rect.width;
    cachedAxisCssH = rect.height;
  }
  if (cachedAxisCssW <= 0 || cachedAxisCssH <= 0) return;
  const dpr = devicePixelRatio || 1;
  const w = Math.round(cachedAxisCssW * dpr);
  const h = Math.round(cachedAxisCssH * dpr);
  if (canvas.width !== w || canvas.height !== h) {
    canvas.width = w;
    canvas.height = h;
  }
  const ctx = canvas.getContext("2d");
  if (!ctx) return;
  ctx.clearRect(0, 0, w, h);
  paintSharedAxis(ctx, state, getSharedAxisMetrics(cachedAxisCssW, state), dpr);
}

export function paintSharedAxis(
  ctx: CanvasRenderingContext2D,
  state: TimelineState,
  metrics: SharedAxisMetrics,
  dpr: number,
): void {
  const theme = state.canvasTheme;
  const left = metrics.leftPx * dpr;
  const plotW = metrics.plotWidthPx * dpr;
  const { tStart, tEnd } = metrics;
  const toX = (tVal: number) => left + timeToPx(tVal, plotW, tStart, tEnd);

  ctx.strokeStyle = theme.tickStroke;
  ctx.lineWidth = Math.max(1, dpr);
  ctx.beginPath();
  ctx.moveTo(left, 0.5);
  ctx.lineTo(left + plotW, 0.5);
  ctx.stroke();

  drawMinorTicks(
    ctx,
    state.division,
    tStart,
    tEnd,
    0,
    3 * dpr,
    theme.tickStroke,
    dpr,
    toX,
    left,
    left + plotW,
  );

  const splits = divisionSplits(state.division, tStart, tEnd);
  const labels = divisionLabels(state.division, splits);
  ctx.font = `${Math.round(11 * dpr)}px ui-monospace, monospace`;
  ctx.textAlign = "center";
  ctx.textBaseline = "top";
  for (let i = 0; i < splits.length; i++) {
    const x = toX(splits[i]);
    if (x < left - 2 || x > left + plotW + 2) continue;
    ctx.strokeStyle = theme.tickStroke;
    ctx.lineWidth = Math.max(1, dpr);
    ctx.beginPath();
    ctx.moveTo(Math.round(x) + 0.5, 0);
    ctx.lineTo(Math.round(x) + 0.5, 6 * dpr);
    ctx.stroke();
    ctx.fillStyle = theme.axisStroke;
    ctx.fillText(`${labels[i]} s`, x, 8 * dpr);
  }

  const drawHandle = (tVal: number | null, color: string, label: string, fillText: string) => {
    if (tVal === null || tVal < tStart || tVal > tEnd) return;
    const x = toX(tVal);
    const hw = Math.max(7, 4 + label.length * 2.5) * dpr;
    const hh = 11 * dpr;
    ctx.save();
    ctx.fillStyle = color;
    ctx.beginPath();
    ctx.moveTo(x, 0);
    ctx.lineTo(x - hw, hh);
    ctx.lineTo(x + hw, hh);
    ctx.closePath();
    ctx.fill();
    ctx.font = `700 ${Math.round(8.5 * dpr)}px ui-monospace, monospace`;
    ctx.fillStyle = fillText;
    ctx.textAlign = "center";
    ctx.textBaseline = "bottom";
    ctx.fillText(label, x, hh + 0.5 * dpr);
    ctx.restore();
  };

  drawHandle(state.sampleCursor, theme.sampleCursor, "S", "#111315");
  for (const pin of state.pins) drawHandle(pin.t, theme.pinColor, pin.label, "#ffffff");
  drawHandle(state.cursorA, theme.cursorA, "A", "#ffffff");
  drawHandle(state.cursorB, theme.cursorB, "B", "#ffffff");
}

type AxisDragTarget = { kind: "S" } | { kind: "A" } | { kind: "B" } | { kind: "pin"; id: number };

export function attachSharedAxisInteractions(
  canvas: HTMLCanvasElement,
  state: TimelineState,
  onCursorMoved: () => void,
): void {
  let dragging: AxisDragTarget | null = null;
  let pendingClickX: number | null = null;

  const localPos = (clientX: number) => {
    const rect = canvas.getBoundingClientRect();
    const metrics = getSharedAxisMetrics(rect.width, state);
    return { metrics, localX: clientX - rect.left - metrics.leftPx };
  };
  const hitCursor = (clientX: number): AxisDragTarget | null => {
    const { metrics, localX } = localPos(clientX);
    const check = (v: number | null) =>
      v !== null &&
      Math.abs(localX - timeToPx(v, metrics.plotWidthPx, metrics.tStart, metrics.tEnd)) <= 9;
    if (check(state.cursorB)) return { kind: "B" };
    if (check(state.cursorA)) return { kind: "A" };
    for (let i = state.pins.length - 1; i >= 0; i--) {
      if (check(state.pins[i].t)) return { kind: "pin", id: state.pins[i].id };
    }
    return check(state.sampleCursor) ? { kind: "S" } : null;
  };
  const timeFromClientX = (clientX: number): number => {
    const { metrics, localX } = localPos(clientX);
    return pxToTime(localX, metrics.plotWidthPx, metrics.tStart, metrics.tEnd);
  };

  canvas.addEventListener("mousedown", (e) => {
    if (e.button !== 0) return;
    const hit = hitCursor(e.clientX);
    if (hit) {
      dragging = hit;
      pendingClickX = null;
      e.preventDefault();
    } else {
      pendingClickX = e.clientX;
    }
  });
  canvas.addEventListener("dblclick", (e) => {
    state.sampleCursor = timeFromClientX(e.clientX);
    state.sampleCursorPinned = true;
    onCursorMoved();
  });
  canvas.addEventListener("mousemove", (e) => {
    if (dragging) return;
    const next = hitCursor(e.clientX) ? "ew-resize" : "default";
    if (canvas.style.cursor !== next) canvas.style.cursor = next;
  });
  window.addEventListener("mousemove", (e) => {
    if (!dragging) return;
    const tVal = timeFromClientX(e.clientX);
    if (dragging.kind === "S") state.sampleCursor = tVal;
    else if (dragging.kind === "A") state.cursorA = tVal;
    else if (dragging.kind === "B") state.cursorB = tVal;
    else {
      const pinId = dragging.id;
      const pin = state.pins.find((p) => p.id === pinId);
      if (pin) pin.t = tVal;
    }
    onCursorMoved();
  });
  window.addEventListener("mouseup", (e) => {
    if (!dragging && pendingClickX !== null && Math.abs(e.clientX - pendingClickX) < 4) {
      state.sampleCursor = timeFromClientX(e.clientX);
      state.sampleCursorPinned = true;
      onCursorMoved();
    }
    pendingClickX = null;
    dragging = null;
  });
}
