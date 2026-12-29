/**
 * Native Preact + Signals FFT Spectrum Analyzer docked inside `#drawer-fft`.
 *
 * Replaces the legacy sandboxed iframe for built-in FFT (`haltd.builtin.fft`)
 * while preserving `<iframe sandbox="allow-scripts">` exclusively for third-party
 * UI plugins. Reuses `CanvasPlot`, `plugins/fft/core.ts`, and `offlineSpectrum`.
 */

import { type Signal, signal } from "@preact/signals";
import { render } from "preact";
import { useCallback, useEffect, useRef, useState } from "preact/hooks";
import {
  type Client,
  SPECTRUM_FLAG_GAP_TRUNCATED,
  SPECTRUM_FLAG_JITTER,
  SPECTRUM_FLAG_ZERO_PADDED,
  type SpectrumResult,
} from "../client";
import { t } from "../i18n";
import {
  findNearestHarmonic,
  formatHz,
  resolveFftWindowSec,
  updatePeakHoldBuffer,
} from "../plugins/fft/core";
import { ampToDb, CanvasPlot, formatFreqLabel } from "./canvasPlot";
import { formatNumber, spanSeconds } from "./math";
import { type HostContextReason, offlineSpectrum } from "./plugins/bridge";
import { isOfflineDerivedSeries, isQueryableServerSeries } from "./seriesSource";
import { colorOf, NS, type TimelineState } from "./state";

export const BUILTIN_FFT_PLUGIN_ID = "haltd.builtin.fft";

const DEBOUNCE_MS = 90;
const LIVE_MIN_INTERVAL_MS = 250;

export interface FftDockController {
  setVisible(open: boolean): void;
  notify(reason: HostContextReason): void;
  focusRange(seriesId?: number | null): void;
  dispose(): void;
}

interface FftSignalState {
  open: Signal<boolean>;
  revision: Signal<number>;
  lastReason: Signal<HostContextReason>;
  forceRequest: Signal<{ seq: number; seriesId: number | null; mode: "visible" | "cursors" }>;
}

function collectEligibleSeries(state: TimelineState) {
  return state.series
    .filter(
      (s) =>
        isQueryableServerSeries(s) ||
        (isOfflineDerivedSeries(s) && state.streamBuffer.hasTrace(s.seriesId)),
    )
    .map((s) => ({
      seriesId: s.seriesId,
      name: s.name,
      color: colorOf(state, s),
    }));
}

function FftDockView(props: { client: Client; state: TimelineState; signals: FftSignalState }) {
  const { client, state, signals } = props;
  const open = signals.open.value;
  const rev = signals.revision.value;
  const reason = signals.lastReason.value;
  const forced = signals.forceRequest.value;

  const eligible = collectEligibleSeries(state);
  const [seriesId, setSeriesId] = useState<number>(0);
  const [rangeMode, setRangeMode] = useState<"visible" | "cursors">("visible");
  const [fftN, setFftN] = useState<number>(0);
  const [winFn, setWinFn] = useState<string>("hann");
  const [scaleMode, setScaleMode] = useState<"db" | "linear">("db");
  const [freqAxis, setFreqAxis] = useState<"linear" | "log">("linear");
  const [peakHold, setPeakHold] = useState<boolean>(false);
  const [status, setStatus] = useState<string>("");
  const [spectrum, setSpectrum] = useState<SpectrumResult | null>(null);

  const plotWrapRef = useRef<HTMLDivElement>(null);
  const plotRef = useRef<CanvasPlot | null>(null);
  const overlayRef = useRef<HTMLCanvasElement | null>(null);
  const peakRef = useRef<{ buffer: Float32Array | null; key: string }>({ buffer: null, key: "" });
  const boundsRef = useRef({ fMin: 0, fMax: 1 });
  const hoverCssXRef = useRef<number | null>(null);
  const reqSeqRef = useRef(0);
  const inFlightRef = useRef(false);
  const debounceRef = useRef<number | undefined>(undefined);
  const spectrumRef = useRef<SpectrumResult | null>(null);
  const optsRef = useRef({ scaleMode, freqAxis, peakHold, seriesId });
  optsRef.current = { scaleMode, freqAxis, peakHold, seriesId };
  spectrumRef.current = spectrum;

  // Keep selected series valid when series list updates.
  const activeSeriesId = eligible.some((s) => s.seriesId === seriesId)
    ? seriesId
    : state.selectedSeriesId !== null && eligible.some((s) => s.seriesId === state.selectedSeriesId)
      ? state.selectedSeriesId
      : (eligible[0]?.seriesId ?? 0);

  useEffect(() => {
    if (activeSeriesId !== seriesId) {
      setSeriesId(activeSeriesId);
    }
  }, [activeSeriesId, seriesId]);

  // Honor explicit range focus requests (e.g., from Floating Selection Capsule).
  const lastForcedSeq = useRef(0);
  useEffect(() => {
    if (forced.seq === lastForcedSeq.current) return;
    lastForcedSeq.current = forced.seq;
    setRangeMode(forced.mode);
    if (forced.seriesId !== null && eligible.some((s) => s.seriesId === forced.seriesId)) {
      setSeriesId(forced.seriesId);
    }
    peakRef.current = { buffer: null, key: "" };
  }, [forced, eligible]);

  const drawOverlay = useCallback(() => {
    const plot = plotRef.current;
    const overlay = overlayRef.current;
    if (!plot || !overlay) return;
    const base = plot.canvas;
    if (base.width <= 0 || base.height <= 0) return;
    if (overlay.width !== base.width || overlay.height !== base.height) {
      overlay.width = base.width;
      overlay.height = base.height;
    }
    overlay.style.width = `${plot.width}px`;
    overlay.style.height = `${plot.height}px`;
    const ctx2d = overlay.getContext("2d");
    if (!ctx2d) return;
    ctx2d.clearRect(0, 0, overlay.width, overlay.height);

    const spec = spectrumRef.current;
    const hoverX = hoverCssXRef.current;
    if (hoverX === null || !spec || spec.bins <= 1 || !(spec.dfHz > 0)) return;

    const dpr = devicePixelRatio || 1;
    const { left, top, width, height } = plot.bbox;
    const { scaleMode: sMode, freqAxis: fAxis } = optsRef.current;
    const { fMin, fMax } = boundsRef.current;
    const theme = state.canvasTheme;
    const rawPx = left + hoverX * dpr;

    const snapped = findNearestHarmonic(spec.harmonics, rawPx, fMin, fMax, 10 * dpr, (hz) =>
      plot.freqToCanvasX(hz, fMin, fMax, fAxis),
    );

    let freqHz: number;
    let amp: number;
    let prefix = "";
    if (snapped) {
      freqHz = snapped.freqHz;
      amp = snapped.amplitude;
      prefix = snapped.order === 1 ? "f0 " : `H${snapped.order} `;
    } else {
      const approxHz = plot.cssXToFreq(hoverX, fMin, fMax, fAxis);
      const k = Math.max(0, Math.min(spec.bins - 1, Math.round(approxHz / spec.dfHz)));
      freqHz = k * spec.dfHz;
      amp = spec.amplitudes[k];
    }

    const cx = Math.round(plot.freqToCanvasX(freqHz, fMin, fMax, fAxis)) + 0.5;
    const yVal = sMode === "db" ? ampToDb(amp) : amp;
    const cy = Math.max(top, Math.min(top + height, plot.valToPos(yVal, "y", true)));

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
  }, [state]);

  const paintPlot = useCallback(() => {
    const plot = plotRef.current;
    if (!plot) return;
    const { scaleMode: sMode, freqAxis: fAxis, peakHold: pHold, seriesId: sid } = optsRef.current;
    const active = state.series.find((s) => s.seriesId === sid);
    const color = active ? colorOf(state, active) : state.canvasTheme.palette[0];
    boundsRef.current = plot.renderSpectrum({
      spectrum: spectrumRef.current,
      peakHold: pHold ? peakRef.current.buffer : null,
      scaleMode: sMode,
      freqAxis: fAxis,
      theme: state.canvasTheme,
      color,
      peakColor: state.canvasTheme.cursorB,
      harmonicColor: state.canvasTheme.cursorA,
    });
  }, [state]);

  // Mount CanvasPlot & ResizeObserver once the pane is rendered.
  useEffect(() => {
    const wrap = plotWrapRef.current;
    if (!wrap) return;
    const width = Math.max(240, wrap.clientWidth || 640);
    const height = Math.max(140, wrap.clientHeight || 168);
    const plot = new CanvasPlot(wrap, {
      width,
      height,
      padding: { top: 10, right: 12, bottom: 22, left: 60 },
      onDraw: drawOverlay,
    });
    const overlay = document.createElement("canvas");
    overlay.className = "track-overlay-canvas";
    wrap.append(overlay);
    plotRef.current = plot;
    overlayRef.current = overlay;

    const onMove = (event: MouseEvent) => {
      const rect = plot.over.getBoundingClientRect();
      hoverCssXRef.current = Math.max(0, Math.min(rect.width, event.clientX - rect.left));
      drawOverlay();
    };
    const onLeave = () => {
      hoverCssXRef.current = null;
      drawOverlay();
    };
    plot.over.addEventListener("mousemove", onMove);
    plot.over.addEventListener("mouseleave", onLeave);

    const ro = new ResizeObserver(() => {
      const w = Math.max(240, Math.floor(wrap.getBoundingClientRect().width) || 640);
      const h = Math.max(140, Math.floor(wrap.getBoundingClientRect().height) || 168);
      if (plot.width !== w || plot.height !== h) {
        plot.setSize({ width: w, height: h });
      }
      paintPlot();
    });
    ro.observe(wrap);

    return () => {
      ro.disconnect();
      plot.over.removeEventListener("mousemove", onMove);
      plot.over.removeEventListener("mouseleave", onLeave);
      overlay.remove();
      plot.destroy();
      plotRef.current = null;
      overlayRef.current = null;
    };
  }, [drawOverlay, paintPlot]);

  const computeSpectrum = useCallback(async () => {
    if (!signals.open.peek()) return;
    const sid = activeSeriesId;
    if (!Number.isFinite(sid) || sid === 0) {
      setSpectrum(null);
      setStatus(t("tl.fft.noSignal"));
      return;
    }

    const span = spanSeconds(state.division);
    const { t0Sec, t1Sec } = resolveFftWindowSec(
      {
        viewRange: { t0Sec: state.viewEnd - span, t1Sec: state.viewEnd },
        cursors: { sSec: state.sampleCursor, aSec: state.cursorA, bSec: state.cursorB },
      },
      rangeMode,
    );
    const t0Ns = Math.round(t0Sec * NS);
    const t1Ns = Math.round(t1Sec * NS);
    if (t1Ns <= t0Ns) {
      setStatus(t("tl.fft.noRange"));
      return;
    }

    const reqId = ++reqSeqRef.current;
    inFlightRef.current = true;
    try {
      const viewId = state.offlineView?.viewId;
      const params: Record<string, unknown> = {
        seriesId: sid,
        t0: t0Ns,
        t1: t1Ns,
        window: winFn,
        average: true,
        ...(fftN > 0 ? { n: fftN } : {}),
        ...(viewId !== undefined ? { viewId } : {}),
      };
      const spec = state.streamBuffer.hasTrace(sid)
        ? await offlineSpectrum(client, params, state.streamBuffer)
        : await client.call<SpectrumResult>("analysis.spectrum", params);
      if (reqId !== reqSeqRef.current) return;
      if (optsRef.current.peakHold) {
        peakRef.current = updatePeakHoldBuffer(peakRef.current, spec);
      }
      setSpectrum(spec);
      const warns: string[] = [];
      if (spec.flags & SPECTRUM_FLAG_JITTER) warns.push(t("tl.fft.warnJitter"));
      if (spec.flags & SPECTRUM_FLAG_GAP_TRUNCATED) warns.push(t("tl.fft.warnGap"));
      if (spec.flags & SPECTRUM_FLAG_ZERO_PADDED) warns.push(t("tl.fft.warnZeroPad"));
      setStatus(warns.join(" · "));
    } catch (err) {
      if (reqId !== reqSeqRef.current) return;
      setSpectrum(null);
      setStatus(err instanceof Error ? err.message : String(err));
    } finally {
      if (reqId === reqSeqRef.current) inFlightRef.current = false;
    }
  }, [activeSeriesId, client, fftN, rangeMode, signals.open, state, winFn]);

  // Trigger resize & paint when drawer opens from hidden state.
  useEffect(() => {
    if (!open) return;
    const raf = window.requestAnimationFrame(() => {
      const wrap = plotWrapRef.current;
      const plot = plotRef.current;
      if (wrap && plot) {
        const w = Math.max(240, Math.floor(wrap.getBoundingClientRect().width) || 640);
        const h = Math.max(140, Math.floor(wrap.getBoundingClientRect().height) || 168);
        if (plot.width !== w || plot.height !== h) {
          plot.setSize({ width: w, height: h });
        }
      }
      paintPlot();
    });
    return () => window.cancelAnimationFrame(raf);
  }, [open, paintPlot]);

  // Re-paint canvas when display options, theme, or spectrum change.
  useEffect(() => {
    if (!open) return;
    paintPlot();
  }, [open, spectrum, scaleMode, freqAxis, peakHold, rev, paintPlot]);

  // Trigger debounced RPC refresh when open, params, or timeline context change.
  useEffect(() => {
    if (!open) return;
    if (reason === "theme") {
      paintPlot();
      return;
    }
    if (reason === "live") {
      if (!inFlightRef.current && rangeMode !== "cursors") {
        void computeSpectrum();
      }
      return;
    }
    if (reason === "cursors" && rangeMode !== "cursors") {
      return;
    }
    if (debounceRef.current !== undefined) window.clearTimeout(debounceRef.current);
    debounceRef.current = window.setTimeout(() => {
      debounceRef.current = undefined;
      void computeSpectrum();
    }, DEBOUNCE_MS);
    return () => {
      if (debounceRef.current !== undefined) {
        window.clearTimeout(debounceRef.current);
        debounceRef.current = undefined;
      }
    };
  }, [open, rev, reason, activeSeriesId, rangeMode, fftN, winFn, computeSpectrum, paintPlot]);

  const f0Text =
    spectrum && spectrum.f0Hz > 0
      ? `${formatHz(spectrum.f0Hz)} (${formatNumber(spectrum.f0Amp, 4)})`
      : "—";
  const thdText = spectrum && spectrum.f0Hz > 0 ? `${(spectrum.thd * 100).toFixed(2)}%` : "—";

  return (
    <div class="fft-native-root">
      <div class="fft-toolbar">
        <select
          id="fft-series"
          class="fft-select"
          title={t("tl.fft.signalTitle")}
          value={String(activeSeriesId)}
          onChange={(e) => {
            peakRef.current = { buffer: null, key: "" };
            setSeriesId(Number((e.target as HTMLSelectElement).value));
          }}
        >
          {eligible.map((s) => (
            <option key={s.seriesId} value={String(s.seriesId)}>
              {s.name}
            </option>
          ))}
        </select>

        <select
          id="fft-range"
          class="fft-select"
          title={t("tl.fft.rangeTitle")}
          value={rangeMode}
          onChange={(e) =>
            setRangeMode(
              (e.target as HTMLSelectElement).value === "cursors" ? "cursors" : "visible",
            )
          }
        >
          <option value="visible">{t("tl.fft.rangeVisible")}</option>
          <option value="cursors">{t("tl.fft.rangeCursors")}</option>
        </select>

        <select
          id="fft-n"
          class="fft-select"
          title={t("tl.fft.nTitle")}
          value={String(fftN)}
          onChange={(e) => {
            peakRef.current = { buffer: null, key: "" };
            setFftN(Number((e.target as HTMLSelectElement).value));
          }}
        >
          <option value="0">{t("tl.fft.nAuto")}</option>
          <option value="1024">N: 1024</option>
          <option value="2048">N: 2048</option>
          <option value="4096">N: 4096</option>
          <option value="8192">N: 8192</option>
          <option value="16384">N: 16384</option>
        </select>

        <select
          id="fft-window"
          class="fft-select"
          title={t("tl.fft.windowTitle")}
          value={winFn}
          onChange={(e) => {
            peakRef.current = { buffer: null, key: "" };
            setWinFn((e.target as HTMLSelectElement).value);
          }}
        >
          <option value="hann">Hann</option>
          <option value="flattop">Flat-top</option>
          <option value="blackman_harris">Blackman-H</option>
          <option value="rect">Rect</option>
        </select>

        <select
          id="fft-scale"
          class="fft-select"
          title={t("tl.fft.scaleTitle")}
          value={scaleMode}
          onChange={(e) =>
            setScaleMode((e.target as HTMLSelectElement).value === "linear" ? "linear" : "db")
          }
        >
          <option value="db">dB</option>
          <option value="linear">{t("tl.fft.scaleLinear")}</option>
        </select>

        <select
          id="fft-freq-axis"
          class="fft-select"
          title={t("tl.fft.freqAxisTitle")}
          value={freqAxis}
          onChange={(e) =>
            setFreqAxis((e.target as HTMLSelectElement).value === "log" ? "log" : "linear")
          }
        >
          <option value="linear">{t("tl.fft.axisLin")}</option>
          <option value="log">{t("tl.fft.axisLog")}</option>
        </select>

        <button
          type="button"
          class="mini-btn"
          aria-pressed={peakHold}
          onClick={() => {
            const next = !peakHold;
            setPeakHold(next);
            if (!next) {
              peakRef.current = { buffer: null, key: "" };
            } else if (spectrumRef.current) {
              peakRef.current = updatePeakHoldBuffer(peakRef.current, spectrumRef.current);
            }
          }}
        >
          {t("tl.fft.peakHold")}
        </button>

        <button
          type="button"
          class="mini-btn"
          onClick={() => {
            peakRef.current = { buffer: null, key: "" };
            paintPlot();
          }}
        >
          {t("tl.fft.peakClear")}
        </button>

        <button type="button" class="mini-btn" onClick={() => void computeSpectrum()}>
          {t("tl.fft.refresh")}
        </button>

        <span class="spacer" />

        <span class="fft-chip mono">
          <span class="fft-chip-label">f0</span>
          <span id="fft-f0-val">{f0Text}</span>
        </span>
        <span class="fft-chip mono">
          <span class="fft-chip-label">THD</span>
          <span id="fft-thd-val">{thdText}</span>
        </span>
        <span class="fft-chip mono">
          <span class="fft-chip-label">fs</span>
          <span id="fft-fs-val">{spectrum ? formatHz(spectrum.fsHz) : "—"}</span>
        </span>
        <span class="fft-chip mono">
          <span class="fft-chip-label">Δf</span>
          <span id="fft-df-val">{spectrum ? `${spectrum.dfHz.toFixed(2)} Hz` : "—"}</span>
        </span>
        <span class="fft-chip mono">
          <span class="fft-chip-label">Avg</span>
          <span id="fft-avg-val">{spectrum ? String(spectrum.averages) : "—"}</span>
        </span>
        {status ? (
          <span id="fft-status" class="fft-status">
            {status}
          </span>
        ) : null}
      </div>

      <div ref={plotWrapRef} id="fft-plot-wrap" class="fft-plot-wrap" />
    </div>
  );
}

export function mountFftDockPane(
  host: HTMLElement | null,
  client: Client,
  state: TimelineState,
): FftDockController {
  const signals: FftSignalState = {
    open: signal(false),
    revision: signal(0),
    lastReason: signal<HostContextReason>("init"),
    forceRequest: signal({ seq: 0, seriesId: null as number | null, mode: "visible" as const }),
  };
  let lastLiveMs = 0;

  if (host) {
    render(<FftDockView client={client} state={state} signals={signals} />, host);
  }

  return {
    setVisible(open) {
      signals.open.value = open;
      if (open) {
        signals.lastReason.value = "view";
        signals.revision.value++;
      }
    },
    notify(reason) {
      if (!signals.open.peek()) return;
      if (reason === "live") {
        const now = performance.now();
        if (now - lastLiveMs < LIVE_MIN_INTERVAL_MS) return;
        lastLiveMs = now;
      }
      signals.lastReason.value = reason;
      signals.revision.value++;
    },
    focusRange(seriesId = null) {
      const prev = signals.forceRequest.peek();
      signals.forceRequest.value = { seq: prev.seq + 1, seriesId, mode: "cursors" };
      signals.open.value = true;
      signals.lastReason.value = "cursors";
      signals.revision.value++;
    },
    dispose() {
      if (host) render(null, host);
    },
  };
}
