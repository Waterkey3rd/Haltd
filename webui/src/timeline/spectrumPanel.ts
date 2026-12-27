import {
  type Client,
  SPECTRUM_FLAG_GAP_TRUNCATED,
  SPECTRUM_FLAG_JITTER,
  SPECTRUM_FLAG_ZERO_PADDED,
  type SpectrumHarmonic,
  type SpectrumResult,
} from "../client";
import { t } from "../i18n";
import { ampToDb, CanvasPlot, formatFreqLabel } from "./canvasPlot";
import { formatNumber, spanSeconds } from "./math";
import { colorOf, NS, type TimelineState } from "./state";

const LIVE_FFT_INTERVAL_MS = 250;
const FFT_PLOT_HEIGHT_PX = 164;

function formatHz(hz: number): string {
  if (!Number.isFinite(hz) || hz <= 0) return "—";
  if (hz >= 1e6) return `${(hz / 1e6).toFixed(3)} MHz`;
  if (hz >= 1e3) return `${(hz / 1e3).toFixed(3)} kHz`;
  return `${hz.toFixed(2)} Hz`;
}

export class SpectrumPanelController {
  private plot: CanvasPlot | null = null;
  private overlay: HTMLCanvasElement | null = null;
  private lastSpectrum: SpectrumResult | null = null;
  private peakHold: Float32Array | null = null;
  private peakKey = "";
  private peakHoldEnabled = false;
  private fMin = 0;
  private fMax = 1;
  private hoverCssX: number | null = null;
  private inFlight = false;
  private reqSeq = 0;
  private lastFetchMs = 0;
  private debounceTimer: number | undefined;
  private seriesSig = "";

  private readonly drawer = document.getElementById("bottom-drawer");
  private readonly pane = document.getElementById("drawer-fft");
  private readonly seriesSel = document.getElementById("fft-series") as HTMLSelectElement | null;
  private readonly rangeSel = document.getElementById("fft-range") as HTMLSelectElement | null;
  private readonly nSel = document.getElementById("fft-n") as HTMLSelectElement | null;
  private readonly winSel = document.getElementById("fft-window") as HTMLSelectElement | null;
  private readonly scaleSel = document.getElementById("fft-scale") as HTMLSelectElement | null;
  private readonly axisSel = document.getElementById("fft-freq-axis") as HTMLSelectElement | null;
  private readonly peakBtn = document.getElementById("fft-peak-hold") as HTMLButtonElement | null;
  private readonly peakClearBtn = document.getElementById(
    "fft-peak-clear",
  ) as HTMLButtonElement | null;
  private readonly refreshBtn = document.getElementById("fft-refresh") as HTMLButtonElement | null;
  private readonly f0El = document.getElementById("fft-f0-val");
  private readonly thdEl = document.getElementById("fft-thd-val");
  private readonly fsEl = document.getElementById("fft-fs-val");
  private readonly dfEl = document.getElementById("fft-df-val");
  private readonly avgEl = document.getElementById("fft-avg-val");
  private readonly statusEl = document.getElementById("fft-status");
  private readonly plotWrap = document.getElementById("fft-plot-wrap");

  constructor(
    private readonly client: Client,
    private readonly state: TimelineState,
  ) {
    this.wireControls();
  }

  isOpen(): boolean {
    return Boolean(this.drawer && !this.drawer.hidden && this.pane && !this.pane.hidden);
  }

  private wireControls(): void {
    this.seriesSel?.addEventListener("change", () => {
      this.clearPeakHold();
      void this.refresh();
    });
    this.rangeSel?.addEventListener("change", () => void this.refresh());
    this.nSel?.addEventListener("change", () => {
      this.clearPeakHold();
      void this.refresh();
    });
    this.winSel?.addEventListener("change", () => {
      this.clearPeakHold();
      void this.refresh();
    });
    this.scaleSel?.addEventListener("change", () => this.render());
    this.axisSel?.addEventListener("change", () => this.render());
    this.peakBtn?.addEventListener("click", () => {
      this.peakHoldEnabled = !this.peakHoldEnabled;
      this.peakBtn?.setAttribute("aria-pressed", String(this.peakHoldEnabled));
      if (!this.peakHoldEnabled) {
        this.clearPeakHold();
      } else if (this.lastSpectrum) {
        this.updatePeakHold(this.lastSpectrum);
      }
      this.render();
    });
    this.peakClearBtn?.addEventListener("click", () => {
      this.clearPeakHold();
      this.render();
    });
    this.refreshBtn?.addEventListener("click", () => void this.refresh());
  }

  private ensurePlot(): CanvasPlot | null {
    if (!this.plotWrap) return null;
    if (this.plot) return this.plot;

    const width = Math.max(240, this.plotWrap.clientWidth || 640);
    this.plot = new CanvasPlot(this.plotWrap, {
      width,
      height: FFT_PLOT_HEIGHT_PX,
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

  syncSeriesOptions(): void {
    if (!this.seriesSel) return;
    const active = this.state.series.filter((s) => s.actualMode !== "none");
    const sig = active.map((s) => `${s.seriesId}:${s.name}`).join("|");
    if (sig === this.seriesSig) return;
    this.seriesSig = sig;
    const prev = Number(this.seriesSel.value);
    this.seriesSel.replaceChildren(...active.map((s) => new Option(s.name, String(s.seriesId))));
    if (active.some((s) => s.seriesId === prev)) {
      this.seriesSel.value = String(prev);
    } else if (
      this.state.selectedSeriesId !== null &&
      active.some((s) => s.seriesId === this.state.selectedSeriesId)
    ) {
      this.seriesSel.value = String(this.state.selectedSeriesId);
    } else if (active.length > 0) {
      this.seriesSel.value = String(active[0].seriesId);
    }
  }

  resize(): void {
    if (!this.isOpen() || !this.plotWrap) return;
    const plot = this.ensurePlot();
    if (!plot) return;
    const width = Math.max(240, this.plotWrap.clientWidth || 640);
    if (plot.width !== width || plot.height !== FFT_PLOT_HEIGHT_PX) {
      plot.setSize({ width, height: FFT_PLOT_HEIGHT_PX });
    } else {
      this.render();
    }
  }

  clearPeakHold(): void {
    this.peakHold = null;
    this.peakKey = "";
  }

  private updatePeakHold(spec: SpectrumResult): void {
    if (!this.peakHoldEnabled) return;
    const key = `${spec.seriesId}|${spec.bins}|${spec.dfHz.toPrecision(6)}`;
    if (!this.peakHold || this.peakHold.length !== spec.bins || this.peakKey !== key) {
      this.peakHold = new Float32Array(spec.amplitudes);
      this.peakKey = key;
      return;
    }
    for (let i = 0; i < spec.bins; i++) {
      if (spec.amplitudes[i] > this.peakHold[i]) {
        this.peakHold[i] = spec.amplitudes[i];
      }
    }
  }

  onLiveTick(): void {
    if (!this.isOpen() || this.inFlight) return;
    if (this.rangeSel?.value === "cursors") return;
    const now = performance.now();
    if (now - this.lastFetchMs < LIVE_FFT_INTERVAL_MS) return;
    void this.refresh();
  }

  scheduleRefresh(onlyMode?: "visible" | "cursors"): void {
    if (!this.isOpen()) return;
    const mode = this.rangeSel?.value === "cursors" ? "cursors" : "visible";
    if (onlyMode && mode !== onlyMode) return;
    if (this.debounceTimer !== undefined) {
      window.clearTimeout(this.debounceTimer);
    }
    this.debounceTimer = window.setTimeout(() => {
      this.debounceTimer = undefined;
      void this.refresh();
    }, 120);
  }

  async refresh(): Promise<void> {
    if (!this.isOpen()) return;
    this.syncSeriesOptions();
    this.ensurePlot();
    this.resize();

    const seriesId = Number(this.seriesSel?.value);
    if (!Number.isFinite(seriesId) || seriesId <= 0) {
      this.lastSpectrum = null;
      this.setStatus(t("tl.fft.noSignal"));
      this.render();
      return;
    }

    let t0Sec: number;
    let t1Sec: number;
    if (
      this.rangeSel?.value === "cursors" &&
      this.state.cursorA !== null &&
      this.state.cursorB !== null
    ) {
      t0Sec = Math.min(this.state.cursorA, this.state.cursorB);
      t1Sec = Math.max(this.state.cursorA, this.state.cursorB);
    } else {
      const span = spanSeconds(this.state.division);
      t1Sec = this.state.viewEnd;
      t0Sec = t1Sec - span;
    }

    const t0Ns = Math.round(t0Sec * NS);
    const t1Ns = Math.round(t1Sec * NS);
    if (t1Ns <= t0Ns) {
      this.setStatus(t("tl.fft.noRange"));
      return;
    }

    const n = Number(this.nSel?.value ?? 0);
    const windowKind = this.winSel?.value || "hann";
    const reqId = ++this.reqSeq;
    this.inFlight = true;
    this.lastFetchMs = performance.now();

    try {
      const spec = await this.client.call<SpectrumResult>("analysis.spectrum", {
        seriesId,
        t0: t0Ns,
        t1: t1Ns,
        window: windowKind,
        average: true,
        ...(n > 0 ? { n } : {}),
      });
      if (reqId !== this.reqSeq) return;
      this.lastSpectrum = spec;
      this.updatePeakHold(spec);
      this.updateReadouts(spec);
      this.render();
    } catch (err) {
      if (reqId !== this.reqSeq) return;
      this.setStatus(err instanceof Error ? err.message : String(err));
    } finally {
      if (reqId === this.reqSeq) {
        this.inFlight = false;
      }
    }
  }

  private setStatus(msg: string): void {
    if (this.statusEl) {
      this.statusEl.textContent = msg;
      this.statusEl.hidden = msg.length === 0;
    }
  }

  private updateReadouts(spec: SpectrumResult): void {
    if (this.f0El) {
      this.f0El.textContent =
        spec.f0Hz > 0 ? `${formatHz(spec.f0Hz)} (${formatNumber(spec.f0Amp, 4)})` : "—";
    }
    if (this.thdEl) {
      this.thdEl.textContent = spec.f0Hz > 0 ? `${(spec.thd * 100).toFixed(2)}%` : "—";
    }
    if (this.fsEl) this.fsEl.textContent = formatHz(spec.fsHz);
    if (this.dfEl) this.dfEl.textContent = `${spec.dfHz.toFixed(2)} Hz`;
    if (this.avgEl) this.avgEl.textContent = String(spec.averages);

    const warns: string[] = [];
    if (spec.flags & SPECTRUM_FLAG_JITTER) warns.push(t("tl.fft.warnJitter"));
    if (spec.flags & SPECTRUM_FLAG_GAP_TRUNCATED) warns.push(t("tl.fft.warnGap"));
    if (spec.flags & SPECTRUM_FLAG_ZERO_PADDED) warns.push(t("tl.fft.warnZeroPad"));
    this.setStatus(warns.join(" · "));
  }

  render(): void {
    const plot = this.ensurePlot();
    if (!plot) return;
    const scaleMode = this.scaleSel?.value === "linear" ? "linear" : "db";
    const freqAxis = this.axisSel?.value === "log" ? "log" : "linear";
    const activeSeries = this.state.series.find(
      (s) => s.seriesId === Number(this.seriesSel?.value),
    );
    const traceColor = activeSeries
      ? colorOf(this.state, activeSeries)
      : this.state.canvasTheme.palette[0];
    const bounds = plot.renderSpectrum({
      spectrum: this.lastSpectrum,
      peakHold: this.peakHoldEnabled ? this.peakHold : null,
      scaleMode,
      freqAxis,
      theme: this.state.canvasTheme,
      color: traceColor,
      peakColor: this.state.canvasTheme.cursorB,
      harmonicColor: this.state.canvasTheme.cursorA,
    });
    this.fMin = bounds.fMin;
    this.fMax = bounds.fMax;
  }

  private drawOverlay(): void {
    if (!this.plot || !this.overlay) return;
    const base = this.plot.canvas;
    if (base.width <= 0 || base.height <= 0) return;
    if (this.overlay.width !== base.width || this.overlay.height !== base.height) {
      this.overlay.width = base.width;
      this.overlay.height = base.height;
    }
    this.overlay.style.width = `${this.plot.width}px`;
    this.overlay.style.height = `${this.plot.height}px`;
    const ctx = this.overlay.getContext("2d");
    if (!ctx) return;
    ctx.clearRect(0, 0, this.overlay.width, this.overlay.height);

    const spec = this.lastSpectrum;
    if (this.hoverCssX === null || !spec || spec.bins <= 1 || !(spec.dfHz > 0)) return;

    const dpr = devicePixelRatio || 1;
    const { left, top, width, height } = this.plot.bbox;
    const scaleMode = this.scaleSel?.value === "linear" ? "linear" : "db";
    const freqAxis = this.axisSel?.value === "log" ? "log" : "linear";
    const theme = this.state.canvasTheme;

    // Harmonic snap within 10 CSS px
    let snapped: SpectrumHarmonic | null = null;
    let bestDistPx = 10 * dpr;
    const rawPx = left + this.hoverCssX * dpr;
    for (const h of spec.harmonics) {
      if (h.freqHz < this.fMin || h.freqHz > this.fMax) continue;
      const hx = this.plot.freqToCanvasX(h.freqHz, this.fMin, this.fMax, freqAxis);
      const dist = Math.abs(hx - rawPx);
      if (dist < bestDistPx) {
        bestDistPx = dist;
        snapped = h;
      }
    }

    let freqHz: number;
    let amp: number;
    let labelPrefix = "";
    if (snapped) {
      freqHz = snapped.freqHz;
      amp = snapped.amplitude;
      labelPrefix = snapped.order === 1 ? "f0 " : `H${snapped.order} `;
    } else {
      const approxHz = this.plot.cssXToFreq(this.hoverCssX, this.fMin, this.fMax, freqAxis);
      const k = Math.max(0, Math.min(spec.bins - 1, Math.round(approxHz / spec.dfHz)));
      freqHz = k * spec.dfHz;
      amp = spec.amplitudes[k];
    }

    const cx = Math.round(this.plot.freqToCanvasX(freqHz, this.fMin, this.fMax, freqAxis)) + 0.5;
    const yVal = scaleMode === "db" ? ampToDb(amp) : amp;
    const cy = Math.max(top, Math.min(top + height, this.plot.valToPos(yVal, "y", true)));

    ctx.save();
    ctx.strokeStyle = snapped ? theme.cursorA : theme.crosshair;
    ctx.lineWidth = Math.max(1, dpr * 0.9);
    ctx.beginPath();
    ctx.moveTo(cx, top);
    ctx.lineTo(cx, top + height);
    ctx.stroke();

    ctx.fillStyle = snapped ? theme.cursorA : theme.hoverBoxText;
    ctx.beginPath();
    ctx.arc(cx, cy, 3.2 * dpr, 0, Math.PI * 2);
    ctx.fill();

    const text = `${labelPrefix}${formatFreqLabel(freqHz)}Hz  ${formatNumber(amp, 4)} (${ampToDb(amp).toFixed(1)} dB)`;
    ctx.font = `600 ${Math.round(10 * dpr)}px ui-monospace, monospace`;
    const padX = 6 * dpr;
    const boxW = ctx.measureText(text).width + padX * 2;
    const boxH = 16 * dpr;
    const bx =
      cx + 8 * dpr + boxW > left + width ? Math.max(left, cx - 8 * dpr - boxW) : cx + 8 * dpr;
    const by = top + 4 * dpr;

    ctx.fillStyle = theme.hoverBoxBg;
    ctx.strokeStyle = snapped ? theme.cursorA : theme.hoverBoxBorder;
    ctx.beginPath();
    ctx.roundRect(bx, by, boxW, boxH, 3 * dpr);
    ctx.fill();
    ctx.stroke();

    ctx.fillStyle = theme.hoverBoxText;
    ctx.textBaseline = "middle";
    ctx.textAlign = "left";
    ctx.fillText(text, bx + padX, by + boxH / 2);
    ctx.restore();
  }
}
