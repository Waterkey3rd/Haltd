export interface HaltSpan {
  from: number;
  to: number | null;
}

export interface DsoViewport {
  readonly ctx: CanvasRenderingContext2D;
  readonly left: number;
  readonly top: number;
  readonly width: number;
  readonly height: number;
  readonly dpr: number;
  readonly xMin: number;
  readonly xMax: number;
  readonly yMin: number;
  readonly yMax: number;
}

export interface DsoDrawOptions {
  readonly strokeColor: string;
  readonly lineWidthCss?: number;
  readonly halts?: readonly HaltSpan[];
  readonly showPoints?: boolean;
}

export interface LodDrawOptions {
  readonly strokeColor: string;
  readonly bandFill: string;
  readonly showBands: boolean;
  readonly lineWidthCss?: number;
  readonly halts?: readonly HaltSpan[];
}

export function hasHaltBetween(halts: readonly HaltSpan[], tPrev: number, tCurr: number): boolean {
  if (halts.length === 0 || tCurr - tPrev <= 0.003) {
    return false;
  }
  for (let i = halts.length - 1; i >= 0; i--) {
    const h = halts[i];
    const hEnd = h.to ?? Infinity;
    if (hEnd < tPrev) {
      break;
    }
    if (h.from < tCurr && hEnd > tPrev) {
      return true;
    }
  }
  return false;
}

function isViewportValid(vp: DsoViewport): boolean {
  return (
    vp.width > 0 &&
    vp.height > 0 &&
    Number.isFinite(vp.xMin) &&
    Number.isFinite(vp.xMax) &&
    Number.isFinite(vp.yMin) &&
    Number.isFinite(vp.yMax) &&
    vp.xMax > vp.xMin &&
    vp.yMax > vp.yMin
  );
}

/**
 * Direct Canvas2D DSO series renderer for arbitrary unaligned `(xs, ys)` slices.
 * - Sparse signals render crisp rectangular-clipped `ctx.stroke()` polylines (with optional dots).
 * - Dense oscillating signals bypass `Path2D` and `ctx.clip()` completely, drawing clamped
 *   integer `ctx.fillRect()` column bars at native blit speed.
 */
export function drawDsoSeries(
  vp: DsoViewport,
  xs: ArrayLike<number>,
  ys: ArrayLike<number>,
  i0: number,
  i1: number,
  opts: DsoDrawOptions,
): void {
  if (!isViewportValid(vp) || xs.length === 0 || i1 < i0) {
    return;
  }
  const start = Math.max(0, i0);
  const end = Math.min(Math.min(xs.length, ys.length) - 1, i1);
  if (end < start) return;

  const { ctx, left: xOff, top: yOff, width: xDim, height: yDim, dpr } = vp;
  const { xMin, xMax, yMin, yMax } = vp;
  const halts = opts.halts ?? [];
  const xRight = xOff + xDim;
  const yBottom = yOff + yDim;
  const xScale = xDim / (xMax - xMin);
  const yScale = yDim / (yMax - yMin);
  const lineWidthPx = Math.max(1, (opts.lineWidthCss ?? 1.05) * dpr);

  const xDimCss = xDim / dpr;
  const sliceLen = end - start + 1;
  let useBars = sliceLen > xDimCss * 0.85;

  if (!useBars && sliceLen > 256) {
    let validCount = 0;
    let estVertTravel = 0;
    let prevPy = NaN;
    for (let i = start; i <= end; i++) {
      const v = ys[i];
      if (!(v === v)) continue;
      validCount++;
      const py = yBottom - (v - yMin) * yScale;
      if (prevPy === prevPy) {
        estVertTravel += Math.abs(py - prevPy);
      }
      prevPy = py;
    }
    if (validCount > xDimCss * 0.85 || (validCount > 256 && estVertTravel > xDim * 4)) {
      useBars = true;
    }
  }

  if (!useBars) {
    drawSparsePolyline(
      vp,
      xs,
      ys,
      start,
      end,
      opts.strokeColor,
      lineWidthPx,
      halts,
      opts.showPoints,
    );
    return;
  }

  // Dense DSO Column Mode: direct clamped fillRect per pixel column (no Path2D, no clip).
  const barW = Math.max(1, Math.round(lineWidthPx));
  const sparseSegs: number[] = [];
  ctx.fillStyle = opts.strokeColor;

  let hasCol = false;
  let curPx = 0;
  let minPy = Infinity;
  let maxPy = -Infinity;
  let firstPy = 0;
  let lastPy = 0;
  let colFirstT = 0;
  let colLastT = 0;

  let hasPrevCol = false;
  let prevPx = 0;
  let prevLastPy = 0;
  let prevLastT = 0;

  const flushColumn = () => {
    if (!hasCol) return;
    const haltedFromPrev = hasPrevCol && hasHaltBetween(halts, prevLastT, colFirstT);
    let topY = minPy;
    let botY = maxPy;

    if (hasPrevCol && !haltedFromPrev) {
      if (curPx - prevPx <= barW) {
        if (prevLastPy < topY) topY = prevLastPy;
        if (prevLastPy > botY) botY = prevLastPy;
      } else {
        sparseSegs.push(prevPx + barW * 0.5, prevLastPy, curPx + barW * 0.5, firstPy);
      }
    }

    if (curPx + barW > xOff && curPx < xRight) {
      const rx = Math.max(xOff, curPx);
      const rw = Math.min(xRight, curPx + barW) - rx;
      const yTop = Math.round(topY);
      const yBot = Math.round(Math.max(topY + barW, botY));
      if (rw > 0 && yBot > yOff && yTop < yBottom) {
        const ry = Math.max(yOff, yTop);
        const rh = Math.max(1, Math.min(yBottom, yBot) - ry);
        ctx.fillRect(rx, ry, rw, rh);
      }
    }

    hasPrevCol = true;
    prevPx = curPx;
    prevLastPy = lastPy;
    prevLastT = colLastT;
  };

  for (let i = start; i <= end; i++) {
    const v = ys[i];
    if (!(v === v)) continue;
    const t = xs[i];
    const px = Math.round(xOff + (t - xMin) * xScale);
    const py = yBottom - (v - yMin) * yScale;

    if (!hasCol) {
      hasCol = true;
      curPx = px;
      minPy = py;
      maxPy = py;
      firstPy = py;
      lastPy = py;
      colFirstT = t;
      colLastT = t;
    } else if (px === curPx && !hasHaltBetween(halts, colLastT, t)) {
      if (py < minPy) minPy = py;
      if (py > maxPy) maxPy = py;
      lastPy = py;
      colLastT = t;
    } else {
      flushColumn();
      hasCol = true;
      curPx = px;
      minPy = py;
      maxPy = py;
      firstPy = py;
      lastPy = py;
      colFirstT = t;
      colLastT = t;
    }
  }
  flushColumn();

  if (sparseSegs.length > 0) {
    ctx.save();
    ctx.beginPath();
    ctx.rect(xOff, yOff, xDim, yDim);
    ctx.clip();
    ctx.strokeStyle = opts.strokeColor;
    ctx.lineWidth = lineWidthPx;
    ctx.lineJoin = "round";
    ctx.lineCap = "round";
    ctx.beginPath();
    for (let i = 0; i < sparseSegs.length; i += 4) {
      ctx.moveTo(sparseSegs[i], sparseSegs[i + 1]);
      ctx.lineTo(sparseSegs[i + 2], sparseSegs[i + 3]);
    }
    ctx.stroke();
    ctx.restore();
  }
}

function drawSparsePolyline(
  vp: DsoViewport,
  xs: ArrayLike<number>,
  ys: ArrayLike<number>,
  start: number,
  end: number,
  strokeColor: string,
  lineWidthPx: number,
  halts: readonly HaltSpan[],
  showPoints?: boolean,
): void {
  const { ctx, left: xOff, top: yOff, width: xDim, height: yDim, dpr, xMin, xMax, yMin, yMax } = vp;
  const yBottom = yOff + yDim;
  const xScale = xDim / (xMax - xMin);
  const yScale = yDim / (yMax - yMin);

  let hasSegment = false;
  let prevT = 0;
  let drewAny = false;

  ctx.save();
  ctx.beginPath();
  ctx.rect(xOff, yOff, xDim, yDim);
  ctx.clip();

  ctx.strokeStyle = strokeColor;
  ctx.lineWidth = lineWidthPx;
  ctx.lineJoin = "round";
  ctx.lineCap = "round";
  ctx.beginPath();

  for (let i = start; i <= end; i++) {
    const v = ys[i];
    if (!(v === v)) continue;
    const t = xs[i];
    const px = xOff + (t - xMin) * xScale;
    const py = yBottom - (v - yMin) * yScale;
    if (!hasSegment || hasHaltBetween(halts, prevT, t)) {
      ctx.moveTo(px, py);
      hasSegment = true;
    } else {
      ctx.lineTo(px, py);
    }
    prevT = t;
    drewAny = true;
  }

  if (drewAny) {
    ctx.stroke();
    if (showPoints && end - start + 1 <= 240) {
      const r = 2.1 * dpr;
      ctx.fillStyle = strokeColor;
      for (let i = start; i <= end; i++) {
        const v = ys[i];
        if (!(v === v)) continue;
        const px = xOff + (xs[i] - xMin) * xScale;
        const py = yBottom - (v - yMin) * yScale;
        if (px >= xOff - r && px <= xOff + xDim + r) {
          ctx.beginPath();
          ctx.arc(px, py, r, 0, Math.PI * 2);
          ctx.fill();
        }
      }
    }
  }
  ctx.restore();
}

/**
 * Direct renderer for backend LOD `(min[], max[])` columns.
 * - `showBands = false`: renders fast DSO vertical bars spanning `[min, max]` per column
 *   with smooth horizontal bridging between adjacent columns.
 * - `showBands = true`: fills translucent min/max envelope polygons and strokes upper/lower bounds.
 */
export function drawLodColumns(
  vp: DsoViewport,
  xs: Float64Array,
  minArr: Float64Array,
  maxArr: Float64Array,
  opts: LodDrawOptions,
): void {
  const columns = Math.min(xs.length, minArr.length, maxArr.length);
  if (!isViewportValid(vp) || columns === 0) return;

  const { ctx, left: xOff, top: yOff, width: xDim, height: yDim, dpr, xMin, xMax, yMin, yMax } = vp;
  const halts = opts.halts ?? [];
  const xRight = xOff + xDim;
  const yBottom = yOff + yDim;
  const xScale = xDim / (xMax - xMin);
  const yScale = yDim / (yMax - yMin);
  const lineWidthPx = Math.max(1, (opts.lineWidthCss ?? 1.05) * dpr);

  if (opts.showBands) {
    drawLodEnvelopeBands(
      vp,
      xs,
      minArr,
      maxArr,
      columns,
      opts.strokeColor,
      opts.bandFill,
      lineWidthPx,
      halts,
    );
    return;
  }

  const barW = Math.max(1, Math.round(lineWidthPx));
  const sparseSegs: number[] = [];
  ctx.fillStyle = opts.strokeColor;

  let hasPrev = false;
  let prevPx = 0;
  let prevMidPy = 0;
  let prevT = 0;

  for (let c = 0; c < columns; c++) {
    const lo = minArr[c];
    const hi = maxArr[c];
    if (!(lo === lo) || !(hi === hi)) continue;
    const t = xs[c];
    const px = Math.round(xOff + (t - xMin) * xScale);
    const topY = yBottom - (hi - yMin) * yScale;
    const botY = yBottom - (lo - yMin) * yScale;
    const midY = (topY + botY) * 0.5;

    let drawTop = topY;
    let drawBot = botY;
    if (hasPrev && !hasHaltBetween(halts, prevT, t)) {
      if (px - prevPx <= barW + 1) {
        if (prevMidPy < drawTop) drawTop = prevMidPy;
        if (prevMidPy > drawBot) drawBot = prevMidPy;
      } else {
        sparseSegs.push(prevPx + barW * 0.5, prevMidPy, px + barW * 0.5, midY);
      }
    }

    const drawX = px === xRight && t <= xMax ? xRight - barW : px;
    if (drawX + barW > xOff && drawX < xRight) {
      const rx = Math.max(xOff, drawX);
      const rw = Math.min(xRight, drawX + barW) - rx;
      const yTop = Math.round(drawTop);
      const yBot = Math.round(Math.max(drawTop + barW, drawBot));
      if (rw > 0 && yBot > yOff && yTop < yBottom) {
        const ry = Math.max(yOff, yTop);
        const rh = Math.max(1, Math.min(yBottom, yBot) - ry);
        ctx.fillRect(rx, ry, rw, rh);
      }
    }

    hasPrev = true;
    prevPx = px;
    prevMidPy = midY;
    prevT = t;
  }

  if (sparseSegs.length > 0) {
    ctx.save();
    ctx.beginPath();
    ctx.rect(xOff, yOff, xDim, yDim);
    ctx.clip();
    ctx.strokeStyle = opts.strokeColor;
    ctx.lineWidth = lineWidthPx;
    ctx.lineJoin = "round";
    ctx.lineCap = "round";
    ctx.beginPath();
    for (let i = 0; i < sparseSegs.length; i += 4) {
      ctx.moveTo(sparseSegs[i], sparseSegs[i + 1]);
      ctx.lineTo(sparseSegs[i + 2], sparseSegs[i + 3]);
    }
    ctx.stroke();
    ctx.restore();
  }
}

function drawLodEnvelopeBands(
  vp: DsoViewport,
  xs: Float64Array,
  minArr: Float64Array,
  maxArr: Float64Array,
  columns: number,
  strokeColor: string,
  bandFill: string,
  lineWidthPx: number,
  halts: readonly HaltSpan[],
): void {
  const { ctx, left: xOff, top: yOff, width: xDim, height: yDim, xMin, xMax, yMin, yMax } = vp;
  const yBottom = yOff + yDim;
  const xScale = xDim / (xMax - xMin);
  const yScale = yDim / (yMax - yMin);

  ctx.save();
  ctx.beginPath();
  ctx.rect(xOff, yOff, xDim, yDim);
  ctx.clip();

  const runX: number[] = [];
  const runTop: number[] = [];
  const runBot: number[] = [];

  const flushRun = () => {
    const n = runX.length;
    if (n === 0) return;
    if (n >= 2) {
      ctx.fillStyle = bandFill;
      ctx.beginPath();
      ctx.moveTo(runX[0], runTop[0]);
      for (let i = 1; i < n; i++) ctx.lineTo(runX[i], runTop[i]);
      for (let i = n - 1; i >= 0; i--) ctx.lineTo(runX[i], runBot[i]);
      ctx.closePath();
      ctx.fill();
    }

    ctx.strokeStyle = strokeColor;
    ctx.lineWidth = lineWidthPx;
    ctx.lineJoin = "round";
    ctx.lineCap = "round";
    ctx.beginPath();
    ctx.moveTo(runX[0], runTop[0]);
    for (let i = 1; i < n; i++) ctx.lineTo(runX[i], runTop[i]);
    ctx.stroke();

    ctx.lineWidth = Math.max(1, lineWidthPx * 0.9);
    ctx.beginPath();
    ctx.moveTo(runX[0], runBot[0]);
    for (let i = 1; i < n; i++) ctx.lineTo(runX[i], runBot[i]);
    ctx.stroke();

    runX.length = 0;
    runTop.length = 0;
    runBot.length = 0;
  };

  let prevT = NaN;
  for (let c = 0; c < columns; c++) {
    const lo = minArr[c];
    const hi = maxArr[c];
    if (!(lo === lo) || !(hi === hi)) continue;
    const t = xs[c];
    if (prevT === prevT && hasHaltBetween(halts, prevT, t)) {
      flushRun();
    }
    runX.push(xOff + (t - xMin) * xScale);
    runTop.push(yBottom - (hi - yMin) * yScale);
    runBot.push(yBottom - (lo - yMin) * yScale);
    prevT = t;
  }
  flushRun();
  ctx.restore();
}
