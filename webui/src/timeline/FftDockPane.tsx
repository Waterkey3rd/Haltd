/**
 * Native Preact + Signals FFT Spectrum Analyzer docked inside the Timeline Inspector.
 */

import { useCallback, useEffect, useRef, useState } from "preact/hooks";
import {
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
import { offlineSpectrum } from "./plugins/bridge";
import { isOfflineDerivedSeries, isQueryableServerSeries } from "./seriesSource";
import { colorOf, NS } from "./state";
import type { TimelineStore } from "./store";

const syncPlotSize = (wrap: HTMLElement | null, plot: CanvasPlot | null) => {
  if (!wrap || !plot) return;
  const w = Math.max(240, Math.floor(wrap.getBoundingClientRect().width) || 640);
  const h = Math.max(140, Math.floor(wrap.getBoundingClientRect().height) || 168);
  if (plot.width !== w || plot.height !== h) plot.setSize({ width: w, height: h });
};

export function FftDockPane({ store, open }: { store: TimelineStore; open: boolean }) {
  const { client, state } = store;
  const notify = store.fftNotify.value;
  const forced = store.fftFocusReq.value;
  void store.uiRev.value;
  void store.localeTick.value;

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
  const hoverXRef = useRef<number | null>(null);
  const reqSeqRef = useRef(0);
  const inFlightRef = useRef(false);
  const lastLiveMsRef = useRef(0);
  const debounceRef = useRef<number | undefined>(undefined);
  const openRef = useRef(open);
  openRef.current = open;
  const specRef = useRef<SpectrumResult | null>(null);
  specRef.current = spectrum;
  const optsRef = useRef({ scaleMode, freqAxis, peakHold, seriesId });
  optsRef.current = { scaleMode, freqAxis, peakHold, seriesId };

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
    setRangeMode("cursors");
    if (forced.seriesId !== null && eligible.some((s) => s.seriesId === forced.seriesId))
      setSeriesId(forced.seriesId);
    peakRef.current = { buffer: null, key: "" };
  }, [forced, eligible]);

  const drawOverlay = useCallback(() => {
    const plot = plotRef.current;
    const ov = overlayRef.current;
    if (!plot || !ov || plot.canvas.width <= 0 || plot.canvas.height <= 0) return;
    if (ov.width !== plot.canvas.width || ov.height !== plot.canvas.height) {
      ov.width = plot.canvas.width;
      ov.height = plot.canvas.height;
    }
    ov.style.width = `${plot.width}px`;
    ov.style.height = `${plot.height}px`;
    const ctx = ov.getContext("2d");
    if (!ctx) return;
    ctx.clearRect(0, 0, ov.width, ov.height);

    const spec = specRef.current;
    const hoverX = hoverXRef.current;
    if (hoverX === null || !spec || spec.bins <= 1 || !(spec.dfHz > 0)) return;

    const dpr = devicePixelRatio || 1;
    const { left, top, width, height } = plot.bbox;
    const { scaleMode: sMode, freqAxis: fAxis } = optsRef.current;
    const { fMin, fMax } = boundsRef.current;
    const theme = state.canvasTheme;
    const snap = findNearestHarmonic(
      spec.harmonics,
      left + hoverX * dpr,
      fMin,
      fMax,
      10 * dpr,
      (hz) => plot.freqToCanvasX(hz, fMin, fMax, fAxis),
    );
    const k = snap
      ? 0
      : Math.max(
          0,
          Math.min(
            spec.bins - 1,
            Math.round(plot.cssXToFreq(hoverX, fMin, fMax, fAxis) / spec.dfHz),
          ),
        );
    const freqHz = snap ? snap.freqHz : k * spec.dfHz;
    const amp = snap ? snap.amplitude : spec.amplitudes[k];
    const prefix = snap ? (snap.order === 1 ? "f0 " : `H${snap.order} `) : "";
    const cx = Math.round(plot.freqToCanvasX(freqHz, fMin, fMax, fAxis)) + 0.5;
    const cy = Math.max(
      top,
      Math.min(top + height, plot.valToPos(sMode === "db" ? ampToDb(amp) : amp, "y", true)),
    );

    ctx.save();
    ctx.strokeStyle = snap ? theme.cursorA : theme.crosshair;
    ctx.lineWidth = Math.max(1, dpr * 0.9);
    ctx.beginPath();
    ctx.moveTo(cx, top);
    ctx.lineTo(cx, top + height);
    ctx.stroke();
    ctx.fillStyle = snap ? theme.cursorA : theme.hoverBoxText;
    ctx.beginPath();
    ctx.arc(cx, cy, 3.2 * dpr, 0, Math.PI * 2);
    ctx.fill();

    const text = `${prefix}${formatFreqLabel(freqHz)}Hz  ${formatNumber(amp, 4)} (${ampToDb(amp).toFixed(1)} dB)`;
    ctx.font = `600 ${Math.round(10 * dpr)}px ui-monospace, monospace`;
    const padX = 6 * dpr;
    const boxW = ctx.measureText(text).width + padX * 2;
    const boxH = 16 * dpr;
    const bx =
      cx + 8 * dpr + boxW > left + width ? Math.max(left, cx - 8 * dpr - boxW) : cx + 8 * dpr;
    const by = top + 4 * dpr;
    ctx.fillStyle = theme.hoverBoxBg;
    ctx.strokeStyle = snap ? theme.cursorA : theme.hoverBoxBorder;
    ctx.beginPath();
    ctx.roundRect(bx, by, boxW, boxH, 3 * dpr);
    ctx.fill();
    ctx.stroke();
    ctx.fillStyle = theme.hoverBoxText;
    ctx.textBaseline = "middle";
    ctx.textAlign = "left";
    ctx.fillText(text, bx + padX, by + boxH / 2);
    ctx.restore();
  }, [state]);

  const paintPlot = useCallback(() => {
    const plot = plotRef.current;
    if (!plot) return;
    const { scaleMode: sMode, freqAxis: fAxis, peakHold: pHold, seriesId: sid } = optsRef.current;
    const active = state.series.find((s) => s.seriesId === sid);
    boundsRef.current = plot.renderSpectrum({
      spectrum: specRef.current,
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
    const ov = Object.assign(document.createElement("canvas"), {
      className: "track-overlay-canvas",
    });
    wrap.append(ov);
    plotRef.current = plot;
    overlayRef.current = ov;

    const onMove = (e: MouseEvent) => {
      const r = plot.over.getBoundingClientRect();
      hoverXRef.current = Math.max(0, Math.min(r.width, e.clientX - r.left));
      drawOverlay();
    };
    const onLeave = () => {
      hoverXRef.current = null;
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
      ov.remove();
      plot.destroy();
      plotRef.current = overlayRef.current = null;
    };
  }, [drawOverlay, paintPlot]);

  const computeSpectrum = useCallback(async () => {
    if (!openRef.current) return;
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
      setStatus(
        [
          spec.flags & SPECTRUM_FLAG_JITTER ? t("tl.fft.warnJitter") : "",
          spec.flags & SPECTRUM_FLAG_GAP_TRUNCATED ? t("tl.fft.warnGap") : "",
          spec.flags & SPECTRUM_FLAG_ZERO_PADDED ? t("tl.fft.warnZeroPad") : "",
        ]
          .filter(Boolean)
          .join(" · "),
      );
    } catch (err) {
      if (reqId !== reqSeqRef.current) return;
      setSpectrum(null);
      setStatus(err instanceof Error ? err.message : String(err));
    } finally {
      if (reqId === reqSeqRef.current) inFlightRef.current = false;
    }
  }, [activeSeriesId, client, fftN, rangeMode, state, winFn]);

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
  }, [open, spectrum, scaleMode, freqAxis, peakHold, notify.seq, paintPlot]);

  useEffect(() => {
    if (!open) return;
    if (notify.reason === "theme") return paintPlot();
    if (notify.reason === "live") {
      const now = performance.now();
      if (!inFlightRef.current && rangeMode !== "cursors" && now - lastLiveMsRef.current >= 250) {
        lastLiveMsRef.current = now;
        void computeSpectrum();
      }
      return;
    }
    if (notify.reason === "cursors" && rangeMode !== "cursors") return;
    if (debounceRef.current !== undefined) window.clearTimeout(debounceRef.current);
    debounceRef.current = window.setTimeout(() => {
      debounceRef.current = undefined;
      void computeSpectrum();
    }, 90);
    return () => {
      if (debounceRef.current !== undefined) window.clearTimeout(debounceRef.current);
      debounceRef.current = undefined;
    };
  }, [
    open,
    notify.seq,
    notify.reason,
    activeSeriesId,
    rangeMode,
    fftN,
    winFn,
    computeSpectrum,
    paintPlot,
  ]);

  const clearPeak = () => {
    peakRef.current = { buffer: null, key: "" };
  };
  const selects: ReadonlyArray<
    [string, string, string, (v: string) => void, ReadonlyArray<[string, string]>]
  > = [
    [
      "fft-series",
      t("tl.fft.signalTitle"),
      String(activeSeriesId),
      (v) => {
        clearPeak();
        setSeriesId(Number(v));
      },
      eligible.map((s) => [String(s.seriesId), s.name]),
    ],
    [
      "fft-range",
      t("tl.fft.rangeTitle"),
      rangeMode,
      (v) => setRangeMode(v === "cursors" ? "cursors" : "visible"),
      [
        ["visible", t("tl.fft.rangeVisible")],
        ["cursors", t("tl.fft.rangeCursors")],
      ],
    ],
    [
      "fft-n",
      t("tl.fft.nTitle"),
      String(fftN),
      (v) => {
        clearPeak();
        setFftN(Number(v));
      },
      [
        ["0", t("tl.fft.nAuto")],
        ...["1024", "2048", "4096", "8192", "16384"].map((n): [string, string] => [n, `N: ${n}`]),
      ],
    ],
    [
      "fft-window",
      t("tl.fft.windowTitle"),
      winFn,
      (v) => {
        clearPeak();
        setWinFn(v);
      },
      [
        ["hann", "Hann"],
        ["flattop", "Flat-top"],
        ["blackman_harris", "Blackman-H"],
        ["rect", "Rect"],
      ],
    ],
    [
      "fft-scale",
      t("tl.fft.scaleTitle"),
      scaleMode,
      (v) => setScaleMode(v === "linear" ? "linear" : "db"),
      [
        ["db", "dB"],
        ["linear", t("tl.fft.scaleLinear")],
      ],
    ],
    [
      "fft-freq-axis",
      t("tl.fft.freqAxisTitle"),
      freqAxis,
      (v) => setFreqAxis(v === "log" ? "log" : "linear"),
      [
        ["linear", t("tl.fft.axisLin")],
        ["log", t("tl.fft.axisLog")],
      ],
    ],
  ];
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
    <div class="ui-col fft-native-root">
      <div class="ui-row fft-toolbar">
        {selects.map(([id, title, value, onChange, opts]) => (
          <select
            key={id}
            id={id}
            class="fft-select"
            title={title}
            value={value}
            onChange={(e) => onChange((e.target as HTMLSelectElement).value)}
          >
            {opts.map(([v, label]) => (
              <option key={v} value={v}>
                {label}
              </option>
            ))}
          </select>
        ))}
        <button
          type="button"
          class="mini-btn"
          aria-pressed={peakHold}
          onClick={() => {
            const next = !peakHold;
            setPeakHold(next);
            if (!next) clearPeak();
            else if (specRef.current)
              peakRef.current = updatePeakHoldBuffer(peakRef.current, specRef.current);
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
            <span class="muted">{label}</span>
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
