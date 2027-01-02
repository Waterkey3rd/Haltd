import type { SpectrumHarmonic, SpectrumResult } from "../client";
import type { CanvasTheme } from "../theme";
import { type DsoViewport, drawDsoSeries, drawLodColumns, type HaltSpan } from "./dsoPaths";
import { divisionSplits, formatAxisSi, stabilizeAutoYRange } from "./math";

export interface PlotBbox {
  left: number;
  top: number;
  width: number;
  height: number;
}

export interface PlotScale {
  min: number | undefined;
  max: number | undefined;
}

export interface PlotPaddingCss {
  top: number;
  right: number;
  bottom: number;
  left: number;
}

export type TimeSeriesLayer =
  | {
      readonly kind: "raw";
      readonly ts: Float64Array;
      readonly vs: Float64Array;
      readonly start: number;
      readonly end: number;
      readonly color: string;
      readonly showPoints?: boolean;
    }
  | {
      readonly kind: "lod";
      readonly xs: Float64Array;
      readonly min: Float64Array;
      readonly max: Float64Array;
      readonly color: string;
    };

export interface TimeDomainRenderOptions {
  readonly xMin: number;
  readonly xMax: number;
  readonly division: number;
  readonly yAuto: boolean;
  readonly yMin: number;
  readonly yMax: number;
  readonly autoYCache: { min: number; max: number } | null;
  readonly theme: CanvasTheme;
  readonly halts: readonly HaltSpan[];
  readonly showBands: boolean;
  readonly bandAlphaHex: string;
  readonly series: readonly TimeSeriesLayer[];
}

export interface TimeDomainRenderResult {
  readonly yMin: number;
  readonly yMax: number;
  readonly autoYCache: { min: number; max: number } | null;
}

export interface SpectrumRenderOptions {
  readonly spectrum: SpectrumResult | null;
  readonly peakHold: Float32Array | null;
  readonly scaleMode: "db" | "linear";
  readonly freqAxis: "linear" | "log";
  readonly theme: CanvasTheme;
  readonly color: string;
  readonly peakColor: string;
  readonly harmonicColor: string;
}

interface SpectrumViewport {
  readonly startBin: number;
  readonly dfHz: number;
  readonly fMin: number;
  readonly fMax: number;
  readonly freqAxis: "linear" | "log";
  readonly scaleMode: "db" | "linear";
  readonly yMin: number;
  readonly yMax: number;
}

export function niceRange(lo: number, hi: number, padFrac = 0.08): [number, number] {
  if (!Number.isFinite(lo) || !Number.isFinite(hi)) {
    return [-1, 1];
  }
  if (hi < lo) {
    const tmp = lo;
    lo = hi;
    hi = tmp;
  }
  if (hi - lo <= 1e-12) {
    const pad = Math.max(1, Math.abs(lo) * 0.1);
    return [lo - pad, hi + pad];
  }
  const span = hi - lo;
  const pad = span * padFrac;
  const nextMin = lo >= 0 && lo - pad < 0 ? 0 : lo - pad;
  const nextMax = hi <= 0 && hi + pad > 0 ? 0 : hi + pad;
  return [nextMin, nextMax];
}

export function niceTicks(min: number, max: number, targetCount: number): number[] {
  if (!Number.isFinite(min) || !Number.isFinite(max) || max <= min || targetCount <= 0) {
    return [];
  }
  const rawStep = (max - min) / Math.max(1, targetCount);
  const exp = Math.floor(Math.log10(rawStep));
  const base = 10 ** exp;
  const frac = rawStep / base;
  const mult = frac <= 1.2 ? 1 : frac <= 2.2 ? 2 : frac <= 3.2 ? 2.5 : frac <= 6.5 ? 5 : 10;
  const step = mult * base;
  const eps = step * 1e-6;
  const first = Math.ceil((min - eps) / step);
  const ticks: number[] = [];
  for (let i = 0; i < 64; i++) {
    const val = (first + i) * step;
    if (val > max + eps) break;
    ticks.push(Math.abs(val) < eps ? 0 : val);
  }
  return ticks;
}

export function logFreqTicks(minHz: number, maxHz: number): number[] {
  if (!(minHz > 0) || !(maxHz > minHz)) return [];
  const startDec = Math.floor(Math.log10(minHz));
  const endDec = Math.ceil(Math.log10(maxHz));
  const ticks: number[] = [];
  for (let dec = startDec; dec <= endDec; dec++) {
    const base = 10 ** dec;
    for (const m of [1, 2, 5]) {
      const f = m * base;
      if (f >= minHz * 0.999 && f <= maxHz * 1.001) {
        ticks.push(f);
      }
    }
  }
  return ticks;
}

export function formatFreqLabel(hz: number): string {
  if (!Number.isFinite(hz) || hz < 0) return "";
  if (hz === 0) return "0";
  if (hz >= 1e6) return `${Number((hz / 1e6).toPrecision(3))}M`;
  if (hz >= 1e3) return `${Number((hz / 1e3).toPrecision(3))}k`;
  if (hz >= 1) return `${Number(hz.toPrecision(3))}`;
  return `${Number((hz * 1e3).toPrecision(3))}m`;
}

export function ampToDb(amp: number, floorDb = -120): number {
  if (!(amp > 0)) return floorDb;
  return Math.max(20 * Math.log10(amp), floorDb);
}

/**
 * Unified lightweight Canvas2D plot engine shared by Time-Domain waveform tracks
 * and the FFT Spectrum analyzer (replaces uPlot completely).
 */
export class CanvasPlot {
  readonly root: HTMLDivElement;
  readonly canvas: HTMLCanvasElement;
  readonly ctx: CanvasRenderingContext2D;
  readonly over: HTMLDivElement;
  readonly scales: { x: PlotScale; y: PlotScale } = {
    x: { min: undefined, max: undefined },
    y: { min: undefined, max: undefined },
  };
  bbox: PlotBbox = { left: 0, top: 0, width: 0, height: 0 };
  width: number;
  height: number;

  private readonly padding: PlotPaddingCss;
  private readonly pixelRatio?: number;
  private onDraw?: () => void;
  private lastTimeOpts: TimeDomainRenderOptions | null = null;
  private lastSpectrumOpts: SpectrumRenderOptions | null = null;

  constructor(
    container: HTMLElement,
    opts: {
      width: number;
      height: number;
      padding: PlotPaddingCss;
      onDraw?: () => void;
      pixelRatio?: number;
    },
  ) {
    this.width = Math.max(120, Math.round(opts.width));
    this.height = Math.max(40, Math.round(opts.height));
    this.padding = opts.padding;
    this.pixelRatio = opts.pixelRatio;
    this.onDraw = opts.onDraw;

    this.root = document.createElement("div");
    this.root.className = "hl-plot";

    this.canvas = document.createElement("canvas");
    this.canvas.className = "hl-plot-canvas";
    const ctx = this.canvas.getContext("2d");
    if (!ctx) {
      throw new Error("Canvas2D context unavailable");
    }
    this.ctx = ctx;

    this.over = document.createElement("div");
    this.over.className = "hl-plot-over";

    this.root.append(this.canvas, this.over);
    container.append(this.root);
    this.syncLayout();
  }

  get dpr(): number {
    return (
      this.pixelRatio ??
      (typeof devicePixelRatio === "number" && devicePixelRatio > 0 ? devicePixelRatio : 1)
    );
  }

  get hasRenderableData(): boolean {
    const spectrum = this.lastSpectrumOpts?.spectrum;
    return Boolean(
      this.lastTimeOpts?.series.length || (spectrum && spectrum.bins > 1 && spectrum.dfHz > 0),
    );
  }

  get rendersEnvelope(): boolean {
    return Boolean(this.lastTimeOpts?.series.some((layer) => layer.kind === "lod"));
  }

  // Borrow the last frame's arrays only for the synchronous redraw.
  renderExport(
    pixelRatio: number,
    theme: CanvasTheme,
    recolor?: (color: string) => string,
  ): CanvasPlot {
    const plot = new CanvasPlot(document.createElement("div"), {
      width: this.width,
      height: this.height,
      padding: this.padding,
      pixelRatio,
    });
    if (this.lastTimeOpts) {
      const opts = this.lastTimeOpts;
      plot.renderTimeDomain({
        ...opts,
        yAuto: false,
        yMin: this.scales.y.min ?? opts.yMin,
        yMax: this.scales.y.max ?? opts.yMax,
        theme,
        bandAlphaHex: theme.isLight ? "24" : "33",
        series: recolor
          ? opts.series.map((layer) => ({ ...layer, color: recolor(layer.color) }))
          : opts.series,
      });
    } else if (this.lastSpectrumOpts) {
      const opts = this.lastSpectrumOpts;
      plot.renderSpectrum({
        ...opts,
        theme,
        color: recolor?.(opts.color) ?? opts.color,
        peakColor: theme.cursorB,
        harmonicColor: theme.cursorA,
      });
    }
    return plot;
  }

  private syncLayout(): void {
    const dpr = this.dpr;
    const wPx = Math.max(1, Math.round(this.width * dpr));
    const hPx = Math.max(1, Math.round(this.height * dpr));
    if (this.canvas.width !== wPx) this.canvas.width = wPx;
    if (this.canvas.height !== hPx) this.canvas.height = hPx;

    const cssW = `${this.width}px`;
    const cssH = `${this.height}px`;
    this.root.style.width = cssW;
    this.root.style.height = cssH;
    this.canvas.style.width = cssW;
    this.canvas.style.height = cssH;

    const leftCss = this.padding.left;
    const topCss = this.padding.top;
    const plotWCss = Math.max(10, this.width - this.padding.left - this.padding.right);
    const plotHCss = Math.max(10, this.height - this.padding.top - this.padding.bottom);

    this.over.style.left = `${leftCss}px`;
    this.over.style.top = `${topCss}px`;
    this.over.style.width = `${plotWCss}px`;
    this.over.style.height = `${plotHCss}px`;

    this.bbox = {
      left: Math.round(leftCss * dpr),
      top: Math.round(topCss * dpr),
      width: Math.round(plotWCss * dpr),
      height: Math.round(plotHCss * dpr),
    };
  }

  setSize(size: { width: number; height: number }): void {
    this.width = Math.max(120, Math.round(size.width));
    this.height = Math.max(40, Math.round(size.height));
    this.syncLayout();
    this.repaint();
  }

  setYScale(min: number, max: number): void {
    if (!(max > min)) return;
    this.scales.y.min = min;
    this.scales.y.max = max;
    if (this.lastTimeOpts) {
      this.lastTimeOpts = { ...this.lastTimeOpts, yAuto: false, yMin: min, yMax: max };
      this.renderTimeDomain(this.lastTimeOpts);
    } else {
      this.onDraw?.();
    }
  }

  repaint(): void {
    if (this.lastTimeOpts) {
      this.renderTimeDomain(this.lastTimeOpts);
    } else if (this.lastSpectrumOpts) {
      this.renderSpectrum(this.lastSpectrumOpts);
    } else {
      this.onDraw?.();
    }
  }

  valToPos(val: number, axis: "x" | "y", canvasPixels = false): number {
    const scale = axis === "x" ? this.scales.x : this.scales.y;
    const min = scale.min ?? 0;
    const max = scale.max ?? 1;
    const span = max - min || 1;
    const frac = (val - min) / span;
    if (axis === "x") {
      return canvasPixels
        ? this.bbox.left + frac * this.bbox.width
        : (frac * this.bbox.width) / this.dpr;
    }
    return canvasPixels
      ? this.bbox.top + (1 - frac) * this.bbox.height
      : ((1 - frac) * this.bbox.height) / this.dpr;
  }

  posToVal(cssPx: number, axis: "x" | "y"): number {
    const scale = axis === "x" ? this.scales.x : this.scales.y;
    const min = scale.min ?? 0;
    const max = scale.max ?? 1;
    const dpr = this.dpr;
    if (axis === "x") {
      const wCss = Math.max(1, this.bbox.width / dpr);
      return min + (cssPx / wCss) * (max - min);
    }
    const hCss = Math.max(1, this.bbox.height / dpr);
    return min + (1 - cssPx / hCss) * (max - min);
  }

  private drawYGridAndLabels(
    yMin: number,
    yMax: number,
    theme: CanvasTheme,
    formatLabel: (v: number) => string = formatAxisSi,
  ): void {
    const ctx = this.ctx;
    const dpr = this.dpr;
    const { left, top, width, height } = this.bbox;
    const targetTicks = Math.max(2, Math.floor(height / (52 * dpr)));
    const ticks = niceTicks(yMin, yMax, targetTicks);
    const yScale = height / Math.max(1e-12, yMax - yMin);
    const yBottom = top + height;

    ctx.save();
    ctx.font = `${Math.round(11 * dpr)}px ui-monospace, monospace`;
    ctx.textAlign = "right";
    ctx.textBaseline = "middle";

    for (const val of ticks) {
      const py = Math.round(yBottom - (val - yMin) * yScale) + 0.5;
      if (py < top - 1 || py > yBottom + 1) continue;

      ctx.strokeStyle = theme.gridMinor;
      ctx.lineWidth = Math.max(1, dpr * 0.75);
      ctx.beginPath();
      ctx.moveTo(left, py);
      ctx.lineTo(left + width, py);
      ctx.stroke();

      ctx.strokeStyle = theme.tickStroke;
      ctx.beginPath();
      ctx.moveTo(left - 4 * dpr, py);
      ctx.lineTo(left, py);
      ctx.stroke();

      ctx.fillStyle = theme.axisStroke;
      ctx.fillText(formatLabel(val), left - 7 * dpr, py);
    }
    ctx.restore();
  }

  renderTimeDomain(opts: TimeDomainRenderOptions): TimeDomainRenderResult {
    this.lastTimeOpts = opts;
    this.lastSpectrumOpts = null;

    const { xMin, xMax, division, theme, halts, showBands, bandAlphaHex, series } = opts;
    this.scales.x.min = xMin;
    this.scales.x.max = xMax;

    let yMin = opts.yMin;
    let yMax = opts.yMax;
    let nextCache = opts.autoYCache;

    if (opts.yAuto) {
      let dataMin = Infinity;
      let dataMax = -Infinity;
      for (const layer of series) {
        if (layer.kind === "raw") {
          for (let i = layer.start; i < layer.end; i++) {
            const t = layer.ts[i];
            if (t < xMin || t > xMax) continue;
            const v = layer.vs[i];
            if (v === v) {
              if (v < dataMin) dataMin = v;
              if (v > dataMax) dataMax = v;
            }
          }
        } else {
          const n = Math.min(layer.xs.length, layer.min.length, layer.max.length);
          for (let i = 0; i < n; i++) {
            const t = layer.xs[i];
            if (t < xMin || t > xMax) continue;
            const lo = layer.min[i];
            const hi = layer.max[i];
            if (lo === lo && lo < dataMin) dataMin = lo;
            if (hi === hi && hi > dataMax) dataMax = hi;
          }
        }
      }
      if (dataMin <= dataMax) {
        nextCache = stabilizeAutoYRange(opts.autoYCache, dataMin, dataMax, (a, b) =>
          niceRange(a, b, 0.08),
        );
        yMin = nextCache.min;
        yMax = nextCache.max;
      } else if (opts.autoYCache) {
        yMin = opts.autoYCache.min;
        yMax = opts.autoYCache.max;
      } else {
        yMin = -1;
        yMax = 1;
      }
    }
    if (!(yMax > yMin)) {
      yMin = -1;
      yMax = 1;
    }
    this.scales.y.min = yMin;
    this.scales.y.max = yMax;

    const ctx = this.ctx;
    const dpr = this.dpr;
    ctx.clearRect(0, 0, this.canvas.width, this.canvas.height);

    const { left, top, width, height } = this.bbox;
    if (width > 0 && height > 0 && xMax > xMin) {
      // Major X division gridlines
      const splits = divisionSplits(division, xMin, xMax);
      const xScale = width / (xMax - xMin);
      ctx.save();
      ctx.strokeStyle = theme.gridMajor;
      ctx.lineWidth = Math.max(1, dpr * 0.75);
      ctx.beginPath();
      for (const t of splits) {
        const px = Math.round(left + (t - xMin) * xScale) + 0.5;
        if (px < left || px > left + width) continue;
        ctx.moveTo(px, top);
        ctx.lineTo(px, top + height);
      }
      ctx.stroke();
      ctx.restore();

      // Y gridlines + SI labels
      this.drawYGridAndLabels(yMin, yMax, theme);

      // Waveforms (raw DSO or backend LOD)
      const vp: DsoViewport = {
        ctx,
        left,
        top,
        width,
        height,
        dpr,
        xMin,
        xMax,
        yMin,
        yMax,
      };
      for (const layer of series) {
        if (layer.kind === "raw") {
          drawDsoSeries(vp, layer.ts, layer.vs, layer.start, layer.end - 1, {
            strokeColor: layer.color,
            halts,
            showPoints: layer.showPoints,
          });
        } else {
          drawLodColumns(vp, layer.xs, layer.min, layer.max, {
            strokeColor: layer.color,
            bandFill: `${layer.color.slice(0, 7)}${bandAlphaHex}`,
            showBands,
            halts,
          });
        }
      }
    }

    this.onDraw?.();
    return { yMin, yMax, autoYCache: nextCache };
  }

  /** Maps frequency Hz -> canvas X pixel according to linear or log10 axis. */
  freqToCanvasX(freqHz: number, fMin: number, fMax: number, freqAxis: "linear" | "log"): number {
    const { left, width } = this.bbox;
    if (freqAxis === "log") {
      const lo = Math.log10(Math.max(1e-6, fMin));
      const hi = Math.log10(Math.max(fMin * 1.001, fMax));
      const clamped = Math.max(1e-6, freqHz);
      return left + ((Math.log10(clamped) - lo) / Math.max(1e-12, hi - lo)) * width;
    }
    return left + ((freqHz - fMin) / Math.max(1e-12, fMax - fMin)) * width;
  }

  /** Maps CSS pixel offset inside `.over` -> frequency Hz. */
  cssXToFreq(cssX: number, fMin: number, fMax: number, freqAxis: "linear" | "log"): number {
    const wCss = Math.max(1, this.bbox.width / this.dpr);
    const frac = Math.max(0, Math.min(1, cssX / wCss));
    if (freqAxis === "log") {
      const lo = Math.log10(Math.max(1e-6, fMin));
      const hi = Math.log10(Math.max(fMin * 1.001, fMax));
      return 10 ** (lo + frac * (hi - lo));
    }
    return fMin + frac * (fMax - fMin);
  }

  renderSpectrum(opts: SpectrumRenderOptions): { fMin: number; fMax: number } {
    this.lastSpectrumOpts = opts;
    this.lastTimeOpts = null;

    const ctx = this.ctx;
    const dpr = this.dpr;
    ctx.clearRect(0, 0, this.canvas.width, this.canvas.height);

    const { spectrum, peakHold, scaleMode, freqAxis, theme, color, peakColor, harmonicColor } =
      opts;
    const { left, top, width, height } = this.bbox;
    if (!spectrum || spectrum.bins <= 1 || !(spectrum.dfHz > 0) || width <= 0 || height <= 0) {
      this.onDraw?.();
      return { fMin: 0, fMax: 1 };
    }

    const startBin = freqAxis === "log" ? 1 : 0;
    const fMin = startBin * spectrum.dfHz;
    const fMax = (spectrum.bins - 1) * spectrum.dfHz;
    this.scales.x.min = fMin;
    this.scales.x.max = fMax;

    // Determine Y bounds across live spectrum + peak hold
    let yMin = scaleMode === "db" ? -100 : 0;
    let yMax = scaleMode === "db" ? 0 : 1;
    let peakVal = -Infinity;
    let floorVal = Infinity;
    for (let k = startBin; k < spectrum.bins; k++) {
      const a = spectrum.amplitudes[k];
      const v = scaleMode === "db" ? ampToDb(a) : a;
      if (v > peakVal) peakVal = v;
      if (v < floorVal) floorVal = v;
      if (peakHold && k < peakHold.length) {
        const pv = scaleMode === "db" ? ampToDb(peakHold[k]) : peakHold[k];
        if (pv > peakVal) peakVal = pv;
      }
    }
    if (scaleMode === "db") {
      const topDb = Math.ceil((Number.isFinite(peakVal) ? peakVal + 6 : 0) / 10) * 10;
      const botDb = Math.max(-120, Math.min(topDb - 40, Math.floor((floorVal - 6) / 20) * 20));
      yMin = botDb;
      yMax = Math.max(botDb + 20, topDb);
    } else {
      yMin = 0;
      yMax = peakVal > 0 ? peakVal * 1.12 : 1;
    }
    this.scales.y.min = yMin;
    this.scales.y.max = yMax;

    // 1. Frequency X gridlines + bottom labels
    const xTicks =
      freqAxis === "log"
        ? logFreqTicks(fMin, fMax)
        : niceTicks(fMin, fMax, Math.max(3, Math.floor(width / (90 * dpr))));
    ctx.save();
    ctx.font = `${Math.round(10.5 * dpr)}px ui-monospace, monospace`;
    ctx.textAlign = "center";
    ctx.textBaseline = "top";
    const yBottom = top + height;
    for (const f of xTicks) {
      const px = Math.round(this.freqToCanvasX(f, fMin, fMax, freqAxis)) + 0.5;
      if (px < left - 1 || px > left + width + 1) continue;
      ctx.strokeStyle = theme.gridMajor;
      ctx.lineWidth = Math.max(1, dpr * 0.75);
      ctx.beginPath();
      ctx.moveTo(px, top);
      ctx.lineTo(px, yBottom);
      ctx.stroke();

      ctx.fillStyle = theme.axisStroke;
      ctx.fillText(`${formatFreqLabel(f)}Hz`, px, yBottom + 4 * dpr);
    }
    ctx.restore();

    // 2. Y gridlines + labels
    this.drawYGridAndLabels(yMin, yMax, theme, (v) =>
      scaleMode === "db" ? `${Math.round(v)}dB` : formatAxisSi(v),
    );

    const svp: SpectrumViewport = {
      startBin,
      dfHz: spectrum.dfHz,
      fMin,
      fMax,
      freqAxis,
      scaleMode,
      yMin,
      yMax,
    };

    // 3. Peak Hold curve (max-per-pixel aggregation so sharp peaks never vanish)
    if (peakHold && peakHold.length === spectrum.bins) {
      this.drawSpectrumCurve(peakHold, svp, peakColor, false, [4 * dpr, 3 * dpr]);
    }

    // 4. Live spectrum curve (with subtle translucent fill under trace)
    this.drawSpectrumCurve(spectrum.amplitudes, svp, color, true, []);

    // 5. Harmonic peak markers (f0, H2..Hn)
    this.drawHarmonicMarkers(spectrum.harmonics, svp, harmonicColor, theme);

    this.onDraw?.();
    return { fMin, fMax };
  }

  private drawSpectrumCurve(
    amps: Float32Array,
    svp: SpectrumViewport,
    strokeColor: string,
    fillUnder: boolean,
    dash: number[],
  ): void {
    const ctx = this.ctx;
    const dpr = this.dpr;
    const { left, top, width, height } = this.bbox;
    const { startBin, dfHz, fMin, fMax, freqAxis, scaleMode, yMin, yMax } = svp;
    const yBottom = top + height;
    const yScale = height / Math.max(1e-12, yMax - yMin);

    // Aggregate peak amplitude per physical pixel column to preserve narrow spectral lines.
    const cols = Math.max(1, Math.ceil(width));
    const colMaxY = new Float32Array(cols).fill(NaN);
    for (let k = startBin; k < amps.length; k++) {
      const px = this.freqToCanvasX(k * dfHz, fMin, fMax, freqAxis) - left;
      const c = Math.max(0, Math.min(cols - 1, Math.round(px)));
      const v = scaleMode === "db" ? ampToDb(amps[k]) : amps[k];
      const py = Math.max(top, Math.min(yBottom, yBottom - (v - yMin) * yScale));
      if (!(colMaxY[c] === colMaxY[c]) || py < colMaxY[c]) {
        colMaxY[c] = py;
      }
    }

    ctx.save();
    ctx.beginPath();
    ctx.rect(left, top, width, height);
    ctx.clip();

    let firstX = -1;
    let lastX = -1;
    ctx.beginPath();
    for (let c = 0; c < cols; c++) {
      const py = colMaxY[c];
      if (!(py === py)) continue;
      const px = left + c + 0.5;
      if (firstX < 0) {
        firstX = px;
        ctx.moveTo(px, py);
      } else {
        ctx.lineTo(px, py);
      }
      lastX = px;
    }

    if (firstX >= 0) {
      if (dash.length > 0) ctx.setLineDash(dash);
      ctx.strokeStyle = strokeColor;
      ctx.lineWidth = Math.max(1, 1.2 * dpr);
      ctx.lineJoin = "round";
      ctx.stroke();

      if (fillUnder && lastX > firstX) {
        ctx.setLineDash([]);
        ctx.lineTo(lastX, yBottom);
        ctx.lineTo(firstX, yBottom);
        ctx.closePath();
        ctx.fillStyle = `${strokeColor.slice(0, 7)}24`;
        ctx.fill();
      }
    }
    ctx.restore();
  }

  private drawHarmonicMarkers(
    harmonics: readonly SpectrumHarmonic[],
    svp: SpectrumViewport,
    color: string,
    theme: CanvasTheme,
  ): void {
    const ctx = this.ctx;
    const dpr = this.dpr;
    const { left, top, width, height } = this.bbox;
    const { fMin, fMax, freqAxis, scaleMode, yMin, yMax } = svp;
    const yBottom = top + height;
    const yScale = height / Math.max(1e-12, yMax - yMin);

    ctx.save();
    ctx.beginPath();
    ctx.rect(left, top, width, height);
    ctx.clip();
    ctx.font = `700 ${Math.round(9.5 * dpr)}px ui-monospace, monospace`;
    ctx.textAlign = "center";
    ctx.textBaseline = "bottom";

    for (const h of harmonics) {
      if (h.freqHz < fMin || h.freqHz > fMax) continue;
      const px = this.freqToCanvasX(h.freqHz, fMin, fMax, freqAxis);
      const v = scaleMode === "db" ? ampToDb(h.amplitude) : h.amplitude;
      const py = Math.max(top + 12 * dpr, Math.min(yBottom, yBottom - (v - yMin) * yScale));

      ctx.strokeStyle = `${color.slice(0, 7)}66`;
      ctx.lineWidth = Math.max(1, 0.8 * dpr);
      ctx.setLineDash([2 * dpr, 2 * dpr]);
      ctx.beginPath();
      ctx.moveTo(px, py);
      ctx.lineTo(px, yBottom);
      ctx.stroke();
      ctx.setLineDash([]);

      ctx.fillStyle = h.order === 1 ? color : theme.axisStroke;
      ctx.beginPath();
      ctx.arc(px, py, (h.order === 1 ? 3 : 2.2) * dpr, 0, Math.PI * 2);
      ctx.fill();
      ctx.fillText(h.order === 1 ? "f0" : `H${h.order}`, px, py - 4 * dpr);
    }
    ctx.restore();
  }

  destroy(): void {
    this.root.remove();
  }
}
