/**
 * Native Preact + Signals FFT Spectrum Analyzer docked inside `#drawer-fft`.
 * Reuses `CanvasPlot`, `plugins/fft/core.ts`, and `offlineSpectrum`.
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

const syncPlotSize = (wrap: HTMLElement | null, plot: CanvasPlot | null) => {
  if (!wrap || !plot) return;
  const w = Math.max(240, Math.floor(wrap.getBoundingClientRect().width) || 640);
  const h = Math.max(140, Math.floor(wrap.getBoundingClientRect().height) || 168);
  if (plot.width !== w || plot.height !== h) plot.setSize({ width: w, height: h });
};

function FftSelect(props: {
  id: string;
  title: string;
  value: string;
  onChange: (v: string) => void;
  options: ReadonlyArray<[string, string]>;
}) {
  return (
    <select
      id={props.id}
      class="fft-select"
      title={props.title}
      value={props.value}
      onChange={(e) => props.onChange((e.target as HTMLSelectElement).value)}
    >
      {props.options.map(([v, label]) => (
        <option key={v} value={v}>
          {label}
        </option>
      ))}
    </select>
  );
}

function FftDockView(props: { client: Client; state: TimelineState; signals: FftSignalState }) {
  const { client, state, signals } = props;
  const open = signals.open.value;
  const rev = signals.revision.value;
  const reason = signals.lastReason.value;
  const forced = signals.forceRequest.value;

  const eligible = state.series
    .filter(
      (s) =>
        isQueryableServerSeries(s) ||
        (isOfflineDerivedSeries(s) && state.streamBuffer.hasTrace(s.seriesId)),
    )
    .map((s) => ({ seriesId: s.seriesId, name: s.name }));

  const [seriesId, setSeriesId] = useState(0);
  const [rangeMode, setRangeMode] = useState<"visible" | "cursors">("visible");
  const [fftN, setFftN] = useState(0);
  const [winFn, setWinFn] = useState("hann");
  const [scaleMode, setScaleMode] = useState<"db" | "linear">("db");
  const [freqAxis, setFreqAxis] = useState<"linear" | "log">("linear");
  const [peakHold, setPeakHold] = useState(false);
  const [status, setStatus] = useState("");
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

  const activeSeriesId = eligible.some((s) => s.seriesId === seriesId)
    ? seriesId
    : state.selectedSeriesId !== null && eligible.some((s) => s.seriesId === state.selectedSeriesId)
      ? state.selectedSeriesId
      : (eligible[0]?.seriesId ?? 0);

  useEffect(() => {
    if (activeSeriesId !== seriesId) setSeriesId(activeSeriesId);
  }, [activeSeriesId, seriesId]);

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
    if (!plot || !overlay || plot.canvas.width <= 0 || plot.canvas.height <= 0) return;
    if (overlay.width !== plot.canvas.width || overlay.height !== plot.canvas.height) {
      overlay.width = plot.canvas.width;
      overlay.height = plot.canvas.height;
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
    const snapped = findNearestHarmonic(
      spec.harmonics,
      left + hoverX * dpr,
      fMin,
      fMax,
      10 * dpr,
      (hz) => plot.freqToCanvasX(hz, fMin, fMax, fAxis),
    );

    let freqHz: number;
    let amp: number;
    let prefix = "";
    if (snapped) {
      freqHz = snapped.freqHz;
      amp = snapped.amplitude;
      prefix = snapped.order === 1 ? "f0 " : `H${snapped.order} `;
    } else {
      const k = Math.max(
        0,
        Math.min(spec.bins - 1, Math.round(plot.cssXToFreq(hoverX, fMin, fMax, fAxis) / spec.dfHz)),
      );
      freqHz = k * spec.dfHz;
      amp = spec.amplitudes[k];
    }

    const cx = Math.round(plot.freqToCanvasX(freqHz, fMin, fMax, fAxis)) + 0.5;
    const cy = Math.max(
      top,
      Math.min(top + height, plot.valToPos(sMode === "db" ? ampToDb(amp) : amp, "y", true)),
    );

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
    boundsRef.current = plot.renderSpectrum({
      spectrum: spectrumRef.current,
      peakHold: pHold ? peakRef.current.buffer : null,
      scaleMode: sMode,
      freqAxis: fAxis,
      theme: state.canvasTheme,
      color: active ? colorOf(state, active) : state.canvasTheme.palette[0],
      peakColor: state.canvasTheme.cursorB,
      harmonicColor: state.canvasTheme.cursorA,
    });
  }, [state]);

  useEffect(() => {
    const wrap = plotWrapRef.current;
    if (!wrap) return;
    const plot = new CanvasPlot(wrap, {
      width: Math.max(240, wrap.clientWidth || 640),
      height: Math.max(140, wrap.clientHeight || 168),
      padding: { top: 10, right: 12, bottom: 22, left: 60 },
      onDraw: drawOverlay,
    });
    const overlay = Object.assign(document.createElement("canvas"), {
      className: "track-overlay-canvas",
    });
    wrap.append(overlay);
    plotRef.current = plot;
    overlayRef.current = overlay;

    const onMove = (e: MouseEvent) => {
      const rect = plot.over.getBoundingClientRect();
      hoverCssXRef.current = Math.max(0, Math.min(rect.width, e.clientX - rect.left));
      drawOverlay();
    };
    const onLeave = () => {
      hoverCssXRef.current = null;
      drawOverlay();
    };
    plot.over.addEventListener("mousemove", onMove);
    plot.over.addEventListener("mouseleave", onLeave);

    const ro = new ResizeObserver(() => {
      syncPlotSize(wrap, plot);
      paintPlot();
    });
    ro.observe(wrap);
    return () => {
      ro.disconnect();
      plot.over.removeEventListener("mousemove", onMove);
      plot.over.removeEventListener("mouseleave", onLeave);
      overlay.remove();
      plot.destroy();
      plotRef.current = overlayRef.current = null;
    };
  }, [drawOverlay, paintPlot]);

  const computeSpectrum = useCallback(async () => {
    if (!signals.open.peek()) return;
    if (!Number.isFinite(activeSeriesId) || activeSeriesId === 0) {
      setSpectrum(null);
      return setStatus(t("tl.fft.noSignal"));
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
    if (t1Ns <= t0Ns) return setStatus(t("tl.fft.noRange"));

    const reqId = ++reqSeqRef.current;
    inFlightRef.current = true;
    try {
      const viewId = state.offlineView?.viewId;
      const params: Record<string, unknown> = {
        seriesId: activeSeriesId,
        t0: t0Ns,
        t1: t1Ns,
        window: winFn,
        average: true,
        ...(fftN > 0 ? { n: fftN } : {}),
        ...(viewId !== undefined ? { viewId } : {}),
      };
      const spec = state.streamBuffer.hasTrace(activeSeriesId)
        ? await offlineSpectrum(client, params, state.streamBuffer)
        : await client.call<SpectrumResult>("analysis.spectrum", params);
      if (reqId !== reqSeqRef.current) return;
      if (optsRef.current.peakHold) peakRef.current = updatePeakHoldBuffer(peakRef.current, spec);
      setSpectrum(spec);
      const warns = [
        spec.flags & SPECTRUM_FLAG_JITTER ? t("tl.fft.warnJitter") : "",
        spec.flags & SPECTRUM_FLAG_GAP_TRUNCATED ? t("tl.fft.warnGap") : "",
        spec.flags & SPECTRUM_FLAG_ZERO_PADDED ? t("tl.fft.warnZeroPad") : "",
      ].filter(Boolean);
      setStatus(warns.join(" · "));
    } catch (err) {
      if (reqId !== reqSeqRef.current) return;
      setSpectrum(null);
      setStatus(err instanceof Error ? err.message : String(err));
    } finally {
      if (reqId === reqSeqRef.current) inFlightRef.current = false;
    }
  }, [activeSeriesId, client, fftN, rangeMode, signals.open, state, winFn]);

  useEffect(() => {
    if (!open) return;
    const raf = window.requestAnimationFrame(() => {
      syncPlotSize(plotWrapRef.current, plotRef.current);
      paintPlot();
    });
    return () => window.cancelAnimationFrame(raf);
  }, [open, paintPlot]);

  useEffect(() => {
    if (open) paintPlot();
  }, [open, spectrum, scaleMode, freqAxis, peakHold, rev, paintPlot]);

  useEffect(() => {
    if (!open) return;
    if (reason === "theme") return paintPlot();
    if (reason === "live") {
      if (!inFlightRef.current && rangeMode !== "cursors") void computeSpectrum();
      return;
    }
    if (reason === "cursors" && rangeMode !== "cursors") return;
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

  const clearPeak = () => {
    peakRef.current = { buffer: null, key: "" };
  };
  const chips: ReadonlyArray<[string, string, string]> = [
    [
      "f0",
      "fft-f0-val",
      spectrum && spectrum.f0Hz > 0
        ? `${formatHz(spectrum.f0Hz)} (${formatNumber(spectrum.f0Amp, 4)})`
        : "—",
    ],
    [
      "THD",
      "fft-thd-val",
      spectrum && spectrum.f0Hz > 0 ? `${(spectrum.thd * 100).toFixed(2)}%` : "—",
    ],
    ["fs", "fft-fs-val", spectrum ? formatHz(spectrum.fsHz) : "—"],
    ["Δf", "fft-df-val", spectrum ? `${spectrum.dfHz.toFixed(2)} Hz` : "—"],
    ["Avg", "fft-avg-val", spectrum ? String(spectrum.averages) : "—"],
  ];

  return (
    <div class="fft-native-root">
      <div class="fft-toolbar">
        <FftSelect
          id="fft-series"
          title={t("tl.fft.signalTitle")}
          value={String(activeSeriesId)}
          onChange={(v) => {
            clearPeak();
            setSeriesId(Number(v));
          }}
          options={eligible.map((s) => [String(s.seriesId), s.name])}
        />
        <FftSelect
          id="fft-range"
          title={t("tl.fft.rangeTitle")}
          value={rangeMode}
          onChange={(v) => setRangeMode(v === "cursors" ? "cursors" : "visible")}
          options={[
            ["visible", t("tl.fft.rangeVisible")],
            ["cursors", t("tl.fft.rangeCursors")],
          ]}
        />
        <FftSelect
          id="fft-n"
          title={t("tl.fft.nTitle")}
          value={String(fftN)}
          onChange={(v) => {
            clearPeak();
            setFftN(Number(v));
          }}
          options={[
            ["0", t("tl.fft.nAuto")],
            ...["1024", "2048", "4096", "8192", "16384"].map((n): [string, string] => [
              n,
              `N: ${n}`,
            ]),
          ]}
        />
        <FftSelect
          id="fft-window"
          title={t("tl.fft.windowTitle")}
          value={winFn}
          onChange={(v) => {
            clearPeak();
            setWinFn(v);
          }}
          options={[
            ["hann", "Hann"],
            ["flattop", "Flat-top"],
            ["blackman_harris", "Blackman-H"],
            ["rect", "Rect"],
          ]}
        />
        <FftSelect
          id="fft-scale"
          title={t("tl.fft.scaleTitle")}
          value={scaleMode}
          onChange={(v) => setScaleMode(v === "linear" ? "linear" : "db")}
          options={[
            ["db", "dB"],
            ["linear", t("tl.fft.scaleLinear")],
          ]}
        />
        <FftSelect
          id="fft-freq-axis"
          title={t("tl.fft.freqAxisTitle")}
          value={freqAxis}
          onChange={(v) => setFreqAxis(v === "log" ? "log" : "linear")}
          options={[
            ["linear", t("tl.fft.axisLin")],
            ["log", t("tl.fft.axisLog")],
          ]}
        />
        <button
          type="button"
          class="mini-btn"
          aria-pressed={peakHold}
          onClick={() => {
            const next = !peakHold;
            setPeakHold(next);
            if (!next) clearPeak();
            else if (spectrumRef.current)
              peakRef.current = updatePeakHoldBuffer(peakRef.current, spectrumRef.current);
          }}
        >
          {t("tl.fft.peakHold")}
        </button>
        <button
          type="button"
          class="mini-btn"
          onClick={() => {
            clearPeak();
            paintPlot();
          }}
        >
          {t("tl.fft.peakClear")}
        </button>
        <button type="button" class="mini-btn" onClick={() => void computeSpectrum()}>
          {t("tl.fft.refresh")}
        </button>
        <span class="spacer" />
        {chips.map(([label, id, val]) => (
          <span key={id} class="fft-chip mono">
            <span class="fft-chip-label">{label}</span>
            <span id={id}>{val}</span>
          </span>
        ))}
        {status && (
          <span id="fft-status" class="fft-status">
            {status}
          </span>
        )}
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
  if (host) render(<FftDockView client={client} state={state} signals={signals} />, host);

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
