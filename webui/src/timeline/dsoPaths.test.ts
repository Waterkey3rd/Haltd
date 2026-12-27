import { describe, expect, it } from "vitest";
import {
  type DsoViewport,
  drawDsoSeries,
  drawLodColumns,
  type HaltSpan,
  hasHaltBetween,
} from "./dsoPaths";

interface RecordedDrawCalls {
  fillRects: Array<{ x: number; y: number; w: number; h: number }>;
  moveTos: number;
  lineTos: number;
  strokes: number;
  fills: number;
  clips: number;
  clipsUsed: number;
}

function makeFakeViewport(
  xMin: number,
  xMax: number,
  widthPx: number,
  heightPx: number,
  xOff = 10,
  yOff = 20,
): { vp: DsoViewport; calls: RecordedDrawCalls } {
  const calls: RecordedDrawCalls = {
    fillRects: [],
    moveTos: 0,
    lineTos: 0,
    strokes: 0,
    fills: 0,
    clips: 0,
    clipsUsed: 0,
  };
  const ctx = {
    strokeStyle: "",
    fillStyle: "",
    lineWidth: 1,
    lineJoin: "miter",
    lineCap: "butt",
    save: () => undefined,
    restore: () => undefined,
    beginPath: () => undefined,
    closePath: () => undefined,
    arc: () => undefined,
    rect: () => {
      calls.clips++;
    },
    clip: () => {
      calls.clipsUsed++;
    },
    moveTo: () => {
      calls.moveTos++;
    },
    lineTo: () => {
      calls.lineTos++;
    },
    stroke: () => {
      calls.strokes++;
    },
    fill: () => {
      calls.fills++;
    },
    fillRect: (x: number, y: number, w: number, h: number) => {
      calls.fillRects.push({ x, y, w, h });
    },
  } as unknown as CanvasRenderingContext2D;
  return {
    vp: {
      ctx,
      left: xOff,
      top: yOff,
      width: widthPx,
      height: heightPx,
      dpr: 1,
      xMin,
      xMax,
      yMin: 0,
      yMax: 100,
    },
    calls,
  };
}

describe("dsoPaths", () => {
  it("detects halts separating samples while bridging non-halt alignment gaps", () => {
    const halts: HaltSpan[] = [{ from: 5.0, to: 6.5 }];
    expect(hasHaltBetween(halts, 4.99, 6.51)).toBe(true);
    expect(hasHaltBetween(halts, 1.0, 2.0)).toBe(false);
    expect(hasHaltBetween(halts, 4.998, 5.0)).toBe(false);
  });

  it("draws sparse data as rectangular-clipped polylines broken across halts", () => {
    const xs = new Float64Array([0, 1, 2, 5, 6, 7]);
    const ys = new Float64Array([10, 20, NaN, 80, 90, 100]);
    const halts: HaltSpan[] = [{ from: 2.5, to: 4.5 }];
    const { vp, calls } = makeFakeViewport(0, 7, 600, 200);
    drawDsoSeries(vp, xs, ys, 0, xs.length - 1, { strokeColor: "#ff5500", halts });
    expect(calls.fillRects).toHaveLength(0);
    expect(calls.moveTos).toBe(2); // initial start + after halt break
    expect(calls.lineTos).toBe(3);
    expect(calls.strokes).toBe(1);
    expect(calls.clipsUsed).toBe(1);
  });

  it("renders dense oscillations with clamped ctx.fillRect columns and zero Path2D usage", () => {
    const prevPath2D = (globalThis as { Path2D?: unknown }).Path2D;
    (globalThis as { Path2D: unknown }).Path2D = () => {
      throw new Error("Path2D must not be constructed in drawDsoSeries");
    };
    try {
      const n = 2000;
      const xs = new Float64Array(n);
      const ys = new Float64Array(n);
      for (let i = 0; i < n; i++) {
        xs[i] = i * 0.001;
        // Include overshoot beyond [0, 100] to verify manual Y clamping without clip().
        ys[i] = 50 + 80 * Math.sin(i * 0.7);
      }
      const xOff = 56;
      const yOff = 12;
      const widthPx = 500;
      const heightPx = 200;
      const { vp, calls } = makeFakeViewport(xs[0], xs[n - 1], widthPx, heightPx, xOff, yOff);
      drawDsoSeries(vp, xs, ys, 0, n - 1, { strokeColor: "#ff5500" });
      expect(calls.clipsUsed).toBe(0);
      expect(calls.fillRects.length).toBeGreaterThanOrEqual(450);
      expect(calls.fillRects.length).toBeLessThanOrEqual(505);
      for (const r of calls.fillRects) {
        expect(r.x).toBeGreaterThanOrEqual(xOff);
        expect(r.x + r.w).toBeLessThanOrEqual(xOff + widthPx);
        expect(r.y).toBeGreaterThanOrEqual(yOff);
        expect(r.y + r.h).toBeLessThanOrEqual(yOff + heightPx);
        expect(r.w).toBeGreaterThan(0);
        expect(r.h).toBeGreaterThan(0);
      }
    } finally {
      if (prevPath2D === undefined) {
        delete (globalThis as { Path2D?: unknown }).Path2D;
      } else {
        (globalThis as { Path2D: unknown }).Path2D = prevPath2D;
      }
    }
  });

  it("renders backend LOD columns both as DSO bars and as translucent envelope bands", () => {
    const xs = new Float64Array([0, 1, 2, 3]);
    const min = new Float64Array([10, 20, 15, 30]);
    const max = new Float64Array([40, 60, 55, 70]);

    const barMock = makeFakeViewport(0, 3, 400, 200);
    drawLodColumns(barMock.vp, xs, min, max, {
      strokeColor: "#4dabf7",
      bandFill: "#4dabf733",
      showBands: false,
    });
    expect(barMock.calls.fillRects).toHaveLength(4);

    const bandMock = makeFakeViewport(0, 3, 400, 200);
    drawLodColumns(bandMock.vp, xs, min, max, {
      strokeColor: "#4dabf7",
      bandFill: "#4dabf733",
      showBands: true,
    });
    expect(bandMock.calls.fills).toBe(1);
    expect(bandMock.calls.strokes).toBe(2);
  });
});
