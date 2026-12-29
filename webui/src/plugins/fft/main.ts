/**
 * Canonical built-in FFT Spectrum Analyzer running inside `<iframe sandbox="allow-scripts">`
 * under strict `CSP: connect-src 'none'`.
 *
 * Communicates exclusively via `window.parent.postMessage` (`haltd:ready`, `haltd:context`,
 * and manifest-whitelisted `analysis.spectrum` RPC calls).
 */

import {
  SPECTRUM_FLAG_GAP_TRUNCATED,
  SPECTRUM_FLAG_JITTER,
  SPECTRUM_FLAG_ZERO_PADDED,
  type SpectrumResult,
} from "../../client";
import { ampToDb, CanvasPlot, formatFreqLabel } from "../../timeline/canvasPlot";
import { formatNumber } from "../../timeline/math";
import type { HostContextSnapshot } from "../../timeline/pluginHost";
import { findNearestHarmonic, formatHz, resolveFftWindowSec, updatePeakHoldBuffer } from "./core";

const NS = 1e9;
const DEBOUNCE_MS = 100;

interface PendingRpc {
  resolve: (value: unknown) => void;
  reject: (err: Error) => void;
}

const pendingRpcs = new Map<number, PendingRpc>();
let nextRpcId = 1;

function callHostRpc<T>(method: string, params: Record<string, unknown>): Promise<T> {
  const id = nextRpcId++;
  return new Promise<T>((resolve, reject) => {
    pendingRpcs.set(id, {
      resolve: (v) => resolve(v as T),
      reject,
    });
    window.parent.postMessage({ id, method, params }, "*");
  });
}

function l10n(locale: string, en: string, zh: string): string {
  return locale === "zh-CN" ? zh : en;
}

class SandboxedFftApp {
  private ctx: HostContextSnapshot | null = null;
  private plot: CanvasPlot | null = null;
  private overlay: HTMLCanvasElement | null = null;
  private lastSpectrum: SpectrumResult | null = null;
  private peak = { buffer: null as Float32Array | null, key: "" };
  private peakHoldEnabled = false;
  private fMin = 0;
  private fMax = 1;
  private hoverCssX: number | null = null;
  private inFlight = false;
  private reqSeq = 0;
  private debounceTimer: number | undefined;
  private seriesSig = "";

  private readonly seriesSel = document.getElementById("fft-series") as HTMLSelectElement;
  private readonly rangeSel = document.getElementById("fft-range") as HTMLSelectElement;
  private readonly nSel = document.getElementById("fft-n") as HTMLSelectElement;
  private readonly winSel = document.getElementById("fft-window") as HTMLSelectElement;
  private readonly scaleSel = document.getElementById("fft-scale") as HTMLSelectElement;
  private readonly axisSel = document.getElementById("fft-freq-axis") as HTMLSelectElement;
  private readonly peakBtn = document.getElementById("fft-peak-hold") as HTMLButtonElement;
  private readonly peakClearBtn = document.getElementById("fft-peak-clear") as HTMLButtonElement;
  private readonly refreshBtn = document.getElementById("fft-refresh") as HTMLButtonElement;
  private readonly f0El = document.getElementById("fft-f0-val") as HTMLElement;
  private readonly thdEl = document.getElementById("fft-thd-val") as HTMLElement;
  private readonly fsEl = document.getElementById("fft-fs-val") as HTMLElement;
  private readonly dfEl = document.getElementById("fft-df-val") as HTMLElement;
  private readonly avgEl = document.getElementById("fft-avg-val") as HTMLElement;
  private readonly statusEl = document.getElementById("fft-status") as HTMLElement;
  private readonly plotWrap = document.getElementById("fft-plot-wrap") as HTMLElement;

  constructor() {
    this.wireControls();
    new ResizeObserver(() => this.resize()).observe(this.plotWrap);
    window.addEventListener("message", (event) => this.onHostMessage(event));
    window.parent.postMessage({ type: "haltd:ready" }, "*");
  }

  private wireControls(): void {
    this.seriesSel.addEventListener("change", () => {
      this.clearPeak();
      void this.refresh();
    });
    this.rangeSel.addEventListener("change", () => void this.refresh());
    this.nSel.addEventListener("change", () => {
      this.clearPeak();
      void this.refresh();
    });
    this.winSel.addEventListener("change", () => {
      this.clearPeak();
      void this.refresh();
    });
    this.scaleSel.addEventListener("change", () => this.render());
    this.axisSel.addEventListener("change", () => this.render());
    this.peakBtn.addEventListener("click", () => {
      this.peakHoldEnabled = !this.peakHoldEnabled;
      this.peakBtn.setAttribute("aria-pressed", String(this.peakHoldEnabled));
      if (!this.peakHoldEnabled) {
        this.clearPeak();
      } else if (this.lastSpectrum) {
        this.peak = updatePeakHoldBuffer(this.peak, this.lastSpectrum);
      }
      this.render();
    });
    this.peakClearBtn.addEventListener("click", () => {
      this.clearPeak();
      this.render();
    });
    this.refreshBtn.addEventListener("click", () => void this.refresh());
  }

  private onHostMessage(event: MessageEvent): void {
    const msg = event.data as Record<string, unknown> | null;
    if (!msg || typeof msg !== "object") return;

    if (typeof msg.id === "number") {
      const pending = pendingRpcs.get(msg.id);
      if (pending) {
        pendingRpcs.delete(msg.id);
        if (typeof msg.error === "string") {
          pending.reject(new Error(msg.error));
        } else {
          pending.resolve(msg.result);
        }
      }
      return;
    }

    if (msg.type === "haltd:context") {
      const next = msg as unknown as HostContextSnapshot;
      this.ctx = next;
      this.applyTheme(next);
      this.syncSeries(next);
      if (next.reason === "theme") {
        this.render();
        return;
      }
      if (next.reason === "live") {
        if (!this.inFlight && this.rangeSel.value !== "cursors") {
          void this.refresh();
        }
        return;
      }
      if (next.reason === "cursors" && this.rangeSel.value !== "cursors") {
        return;
      }
      this.scheduleRefresh();
    }
  }

  private applyTheme(ctx: HostContextSnapshot): void {
    const root = document.documentElement;
    root.dataset.theme = ctx.themeKind;
    root.style.colorScheme =
      ctx.themeKind === "light" || ctx.themeKind === "hc-light" ? "light" : "dark";
    for (const [k, v] of Object.entries(ctx.cssVars)) {
      root.style.setProperty(k, v);
    }
    this.peakBtn.textContent = l10n(ctx.locale, "Peak Hold", "峰值保持");
    this.peakClearBtn.textContent = l10n(ctx.locale, "Reset", "重置");
    this.refreshBtn.textContent = l10n(ctx.locale, "Refresh", "刷新");
    this.rangeSel.options[0].textContent = l10n(ctx.locale, "Visible", "当前视图");
    this.rangeSel.options[1].textContent = l10n(ctx.locale, "Cursor A..B", "光标 A..B");
  }

  private syncSeries(ctx: HostContextSnapshot): void {
    const sig = ctx.series.map((s) => `${s.seriesId}:${s.name}`).join("|");
    if (sig === this.seriesSig) return;
    this.seriesSig = sig;
    const prev = Number(this.seriesSel.value);
    this.seriesSel.replaceChildren(
      ...ctx.series.map((s) => new Option(s.name, String(s.seriesId))),
    );
    if (ctx.series.some((s) => s.seriesId === prev)) {
      this.seriesSel.value = String(prev);
    } else if (
      ctx.selectedSeriesId !== null &&
      ctx.series.some((s) => s.seriesId === ctx.selectedSeriesId)
    ) {
      this.seriesSel.value = String(ctx.selectedSeriesId);
    } else if (ctx.series.length > 0) {
      this.seriesSel.value = String(ctx.series[0].seriesId);
    }
  }

  private clearPeak(): void {
    this.peak = { buffer: null, key: "" };
  }

  private ensurePlot(): CanvasPlot {
    if (this.plot) return this.plot;
    const width = Math.max(240, this.plotWrap.clientWidth || 640);
    const height = Math.max(140, this.plotWrap.clientHeight || 164);
    this.plot = new CanvasPlot(this.plotWrap, {
      width,
      height,
      padding: { top: 10, right: 12, bottom: 22, left: 60 },
      onDraw: () => this.drawOverlay(),
    });
    this.overlay = document.createElement("canvas");
    this.overlay.className = "track-overlay-canvas";
    this.plotWrap.append(this.overlay);

    this.plot.over.addEventListener("mousemove", (event) => {
      if (!this.plot) return;
      const rect = this.plot.over.getBoundingClientRect();
      this.hoverCssX = Math.max(0, Math.min(rect.width, event.clientX - rect.left));
      this.drawOverlay();
    });
    this.plot.over.addEventListener("mouseleave", () => {
      this.hoverCssX = null;
      this.drawOverlay();
    });
    return this.plot;
  }

  private resize(): void {
    const plot = this.ensurePlot();
    const width = Math.max(240, this.plotWrap.clientWidth || 640);
    const height = Math.max(140, this.plotWrap.clientHeight || 164);
    if (plot.width !== width || plot.height !== height) {
      plot.setSize({ width, height });
    } else {
      this.render();
    }
  }

  private scheduleRefresh(): void {
    if (this.debounceTimer !== undefined) {
      window.clearTimeout(this.debounceTimer);
    }
    this.debounceTimer = window.setTimeout(() => {
      this.debounceTimer = undefined;
      void this.refresh();
    }, DEBOUNCE_MS);
  }

  private setStatus(msg: string): void {
    this.statusEl.textContent = msg;
    this.statusEl.hidden = msg.length === 0;
  }

  private async refresh(): Promise<void> {
    if (!this.ctx) return;
    this.ensurePlot();
    const locale = this.ctx.locale;
    const seriesId = Number(this.seriesSel.value);
    if (!Number.isFinite(seriesId) || seriesId === 0) {
      this.lastSpectrum = null;
      this.setStatus(
        l10n(locale, "Add a signal on Timeline to analyze FFT", "在时间轴添加信号即可分析 FFT"),
      );
      this.render();
      return;
    }

    const mode = this.rangeSel.value === "cursors" ? "cursors" : "visible";
    const { t0Sec, t1Sec } = resolveFftWindowSec(this.ctx, mode);
    const t0Ns = Math.round(t0Sec * NS);
    const t1Ns = Math.round(t1Sec * NS);
    if (t1Ns <= t0Ns) {
      this.setStatus(l10n(locale, "Select a non-empty time window", "请选择非空时间窗口"));
      return;
    }

    const n = Number(this.nSel.value || 0);
    const reqId = ++this.reqSeq;
    this.inFlight = true;
    try {
      const spec = await callHostRpc<SpectrumResult>("analysis.spectrum", {
        seriesId,
        t0: t0Ns,
        t1: t1Ns,
        window: this.winSel.value || "hann",
        average: true,
        ...(n > 0 ? { n } : {}),
      });
      if (reqId !== this.reqSeq) return;
      this.lastSpectrum = spec;
      if (this.peakHoldEnabled) {
        this.peak = updatePeakHoldBuffer(this.peak, spec);
      }
      this.updateReadouts(spec, locale);
      this.render();
    } catch (err) {
      if (reqId !== this.reqSeq) return;
      this.lastSpectrum = null;
      this.render();
      this.setStatus(err instanceof Error ? err.message : String(err));
    } finally {
      if (reqId === this.reqSeq) this.inFlight = false;
    }
  }

  private updateReadouts(spec: SpectrumResult, locale: string): void {
    this.f0El.textContent =
      spec.f0Hz > 0 ? `${formatHz(spec.f0Hz)} (${formatNumber(spec.f0Amp, 4)})` : "—";
    this.thdEl.textContent = spec.f0Hz > 0 ? `${(spec.thd * 100).toFixed(2)}%` : "—";
    this.fsEl.textContent = formatHz(spec.fsHz);
    this.dfEl.textContent = `${spec.dfHz.toFixed(2)} Hz`;
    this.avgEl.textContent = String(spec.averages);

    const warns: string[] = [];
    if (spec.flags & SPECTRUM_FLAG_JITTER) {
      warns.push(l10n(locale, "Non-uniform sampling jitter", "采样抖动较大"));
    }
    if (spec.flags & SPECTRUM_FLAG_GAP_TRUNCATED) {
      warns.push(l10n(locale, "Truncated at gap", "存在断点已截断"));
    }
    if (spec.flags & SPECTRUM_FLAG_ZERO_PADDED) {
      warns.push(l10n(locale, "Zero-padded", "已补零"));
    }
    this.setStatus(warns.join(" · "));
  }

  private render(): void {
    if (!this.ctx) return;
    const plot = this.ensurePlot();
    const scaleMode = this.scaleSel.value === "linear" ? "linear" : "db";
    const freqAxis = this.axisSel.value === "log" ? "log" : "linear";
    const active = this.ctx.series.find((s) => s.seriesId === Number(this.seriesSel.value));
    const color = active ? active.color : this.ctx.canvasTheme.palette[0];
    const bounds = plot.renderSpectrum({
      spectrum: this.lastSpectrum,
      peakHold: this.peakHoldEnabled ? this.peak.buffer : null,
      scaleMode,
      freqAxis,
      theme: this.ctx.canvasTheme,
      color,
      peakColor: this.ctx.canvasTheme.cursorB,
      harmonicColor: this.ctx.canvasTheme.cursorA,
    });
    this.fMin = bounds.fMin;
    this.fMax = bounds.fMax;
  }

  private drawOverlay(): void {
    if (!this.plot || !this.overlay || !this.ctx) return;
    const base = this.plot.canvas;
    if (base.width <= 0 || base.height <= 0) return;
    if (this.overlay.width !== base.width || this.overlay.height !== base.height) {
      this.overlay.width = base.width;
      this.overlay.height = base.height;
    }
    this.overlay.style.width = `${this.plot.width}px`;
    this.overlay.style.height = `${this.plot.height}px`;
    const ctx2d = this.overlay.getContext("2d");
    if (!ctx2d) return;
    ctx2d.clearRect(0, 0, this.overlay.width, this.overlay.height);

    const spec = this.lastSpectrum;
    if (this.hoverCssX === null || !spec || spec.bins <= 1 || !(spec.dfHz > 0)) return;

    const dpr = devicePixelRatio || 1;
    const { left, top, width, height } = this.plot.bbox;
    const scaleMode = this.scaleSel.value === "linear" ? "linear" : "db";
    const freqAxis = this.axisSel.value === "log" ? "log" : "linear";
    const theme = this.ctx.canvasTheme;
    const rawPx = left + this.hoverCssX * dpr;

    const snapped = findNearestHarmonic(
      spec.harmonics,
      rawPx,
      this.fMin,
      this.fMax,
      10 * dpr,
      (hz) => this.plot!.freqToCanvasX(hz, this.fMin, this.fMax, freqAxis),
    );

    let freqHz: number;
    let amp: number;
    let prefix = "";
    if (snapped) {
      freqHz = snapped.freqHz;
      amp = snapped.amplitude;
      prefix = snapped.order === 1 ? "f0 " : `H${snapped.order} `;
    } else {
      const approxHz = this.plot.cssXToFreq(this.hoverCssX, this.fMin, this.fMax, freqAxis);
      const k = Math.max(0, Math.min(spec.bins - 1, Math.round(approxHz / spec.dfHz)));
      freqHz = k * spec.dfHz;
      amp = spec.amplitudes[k];
    }

    const cx = Math.round(this.plot.freqToCanvasX(freqHz, this.fMin, this.fMax, freqAxis)) + 0.5;
    const yVal = scaleMode === "db" ? ampToDb(amp) : amp;
    const cy = Math.max(top, Math.min(top + height, this.plot.valToPos(yVal, "y", true)));

    ctx2d.save();
    ctx2d.strokeStyle = snapped ? theme.cursorA : theme.crosshair;
    ctx2d.lineWidth = Math.max(1, dpr * 0.9);
    ctx2d.beginPath();
    ctx2d.moveTo(cx, top);
    ctx2d.lineTo(cx, top + height);
    ctx2d.stroke();

    ctx2d.fillStyle = snapped ? theme.cursorA : theme.hoverBoxText;
    ctx2d.beginPath();
    ctx2d.arc(cx, cy, 3.2 * dpr, 0, Math.PI * 2);
    ctx2d.fill();

    const text = `${prefix}${formatFreqLabel(freqHz)}Hz  ${formatNumber(amp, 4)} (${ampToDb(amp).toFixed(1)} dB)`;
    ctx2d.font = `600 ${Math.round(10 * dpr)}px ui-monospace, monospace`;
    const padX = 6 * dpr;
    const boxW = ctx2d.measureText(text).width + padX * 2;
    const boxH = 16 * dpr;
    const bx =
      cx + 8 * dpr + boxW > left + width ? Math.max(left, cx - 8 * dpr - boxW) : cx + 8 * dpr;
    const by = top + 4 * dpr;

    ctx2d.fillStyle = theme.hoverBoxBg;
    ctx2d.strokeStyle = snapped ? theme.cursorA : theme.hoverBoxBorder;
    ctx2d.beginPath();
    ctx2d.roundRect(bx, by, boxW, boxH, 3 * dpr);
    ctx2d.fill();
    ctx2d.stroke();

    ctx2d.fillStyle = theme.hoverBoxText;
    ctx2d.textBaseline = "middle";
    ctx2d.textAlign = "left";
    ctx2d.fillText(text, bx + padX, by + boxH / 2);
    ctx2d.restore();
  }
}

new SandboxedFftApp();
