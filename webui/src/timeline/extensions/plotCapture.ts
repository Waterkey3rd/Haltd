import { operator } from "../../operator";
import type { CanvasTheme } from "../../theme";
import { l } from "../analysis/modalKit";
import type { CanvasPlot } from "../canvasPlot";
import { drawTrackOverlay, paintSharedAxis } from "../cursors";
import { formatSeconds } from "../math";
import { colorOf, isSeriesVisible, type TimelineState, type TrackRow } from "../state";
import type { TimelineStore } from "../store";

export interface PlotCaptureField {
  id: string;
  label: string;
  value: string;
  moving?: boolean;
}

export interface CapturedPlot {
  width: number;
  height: number;
  legend: readonly { label: string; color: string }[];
  draw(
    destination: CanvasRenderingContext2D,
    overlay: HTMLCanvasElement,
    scale: number,
    paper: boolean,
    marks: boolean,
    reusePixels: boolean,
    transparent?: boolean,
  ): void;
}

export interface PlotCapture {
  key: string;
  title: string;
  theme: PlotCaptureTheme;
  paperTheme: PlotCaptureTheme;
  plots: readonly CapturedPlot[];
  notes: readonly string[];
  fields: readonly PlotCaptureField[];
  drawTimeAxis?(destination: CanvasRenderingContext2D, paper: boolean, marks: boolean): void;
}

type PlotCaptureTheme = Readonly<Pick<CanvasTheme, "bg" | "plotBg" | "axisStroke" | "isLight">> & {
  readonly palette: readonly string[];
};

const captureThemes = new WeakMap<CanvasTheme, PlotCaptureTheme>();

function captureTheme(theme: CanvasTheme): PlotCaptureTheme {
  const previous = captureThemes.get(theme);
  if (previous) return previous;
  const { bg, plotBg, axisStroke, isLight } = theme;
  const capture = Object.freeze({
    bg,
    plotBg,
    axisStroke,
    isLight,
    palette: Object.freeze([...theme.palette]),
  });
  captureThemes.set(theme, capture);
  return capture;
}

export function captureKey(store: TimelineStore): string {
  const binding = operator.peek();
  return JSON.stringify([
    store.state.viewEpoch,
    store.state.offlineView?.viewId,
    binding?.sessionId,
    binding?.generation,
    store.state.lastConnectedTarget,
  ]);
}

export function captureFields(store: TimelineStore, spectrum = false): PlotCaptureField[] {
  const fields = [
    {
      id: "source",
      label: l("Source", "来源"),
      value: spectrum
        ? l("FFT spectrum", "FFT 频谱")
        : store.state.offlineView
          ? l("Recorded run", "历史录波")
          : l("Live view", "实时视图"),
    },
  ];
  const device = store.deviceLabel.peek();
  if (device && !store.state.offlineView)
    fields.push({ id: "device", label: l("Device", "设备"), value: device });
  return fields;
}

function overlayState(state: TimelineState, theme: CanvasTheme, marks: boolean): TimelineState {
  return {
    ...state,
    canvasTheme: theme,
    hoverRelX: null,
    boxSelect: null,
    sampleCursor: marks && state.sampleCursorPinned ? state.sampleCursor : null,
    cursorA: marks ? state.cursorA : null,
    cursorB: marks ? state.cursorB : null,
    pins: marks ? state.pins : [],
  };
}

export function capturePlots(
  store: TimelineStore,
  title: string,
  inputs: readonly {
    plot: CanvasPlot;
    track?: TrackRow;
    legend: { label: string; color: string }[];
  }[],
  fields: readonly PlotCaptureField[],
  notes: readonly string[],
): PlotCapture {
  const state = store.state;
  const theme = state.canvasTheme;
  const paperTheme = {
    ...store.themeManager.getCanvasTheme("light"),
    bg: "#ffffff",
    plotBg: "#ffffff",
  };
  const palette = new Map<string, string>();
  for (const { legend } of inputs) {
    for (const { color } of legend) {
      if (!palette.has(color))
        palette.set(color, paperTheme.palette[palette.size % paperTheme.palette.length]);
    }
  }
  const recolor = (color: string) => palette.get(color) ?? paperTheme.palette[0];
  const first = inputs[0];
  return {
    key:
      captureKey(store) +
      JSON.stringify(
        inputs.map(({ plot, track, legend }) => [plot.width, plot.height, track?.name, legend]),
      ),
    title,
    theme: captureTheme(theme),
    paperTheme: captureTheme(paperTheme),
    notes,
    fields,
    plots: inputs.map(({ plot, track, legend }) => ({
      width: plot.width,
      height: plot.height,
      legend,
      draw(ctx, overlay, scale, paper, marks, reusePixels, transparent) {
        const palette = paper ? paperTheme : theme;
        const target =
          reusePixels && !paper
            ? plot
            : plot.renderExport(scale, palette, paper ? recolor : undefined);
        if (!transparent) {
          ctx.fillStyle = palette.plotBg;
          ctx.fillRect(0, 0, plot.width, plot.height);
        }
        ctx.drawImage(target.canvas, 0, 0, plot.width, plot.height);
        if (track) {
          drawTrackOverlay(overlayState(state, palette, marks), {
            ...track,
            plot: target,
            overlayCanvas: overlay,
          });
          ctx.drawImage(overlay, 0, 0, plot.width, plot.height);
        }
        if (target !== plot) {
          target.destroy();
          target.canvas.width = 1;
        }
      },
    })),
    drawTimeAxis: first?.track
      ? (ctx, paper, marks) => {
          const { plot } = first;
          paintSharedAxis(
            ctx,
            overlayState(state, paper ? paperTheme : theme, marks),
            {
              leftPx: plot.bbox.left / plot.dpr,
              plotWidthPx: plot.bbox.width / plot.dpr,
              tStart: plot.scales.x.min ?? 0,
              tEnd: plot.scales.x.max ?? 0,
            },
            1,
          );
        }
      : undefined,
  };
}

export function captureTimeline(store: TimelineStore, trackName?: string): PlotCapture | null {
  if (store.activeSurface.peek() !== "timeline") return null;
  const { state } = store;
  const tracks = state.tracks.filter(
    (track) =>
      (trackName === undefined || track.name === trackName) &&
      !state.groupYScales.get(track.name)?.collapsed &&
      track.members.some((member) => isSeriesVisible(state, member)),
  );
  const first = tracks[0]?.plot;
  if (!first || !tracks.some((track) => track.plot.hasRenderableData)) return null;
  const { min, max } = first.scales.x;
  if (
    min === undefined ||
    max === undefined ||
    max <= min ||
    tracks.some(
      (track) =>
        track.renderedViewEpoch !== state.viewEpoch ||
        track.plot.scales.x.min !== min ||
        track.plot.scales.x.max !== max ||
        track.plot.width !== first.width,
    )
  )
    return null;
  const fields = captureFields(store);
  fields.push({
    id: "range",
    label: l("Time window", "时间窗"),
    value: formatSeconds(min) + " – " + formatSeconds(max),
    moving: true,
  });
  const visible = tracks.map((track) =>
    track.members.filter((member) => isSeriesVisible(state, member)),
  );
  fields.push(
    { id: "duration", label: l("Duration", "时长"), value: formatSeconds(max - min), moving: true },
    { id: "signals", label: l("Signals", "信号数"), value: String(visible.flat().length) },
    { id: "tracks", label: l("Tracks", "轨道数"), value: String(tracks.length) },
  );
  const rates = new Set(visible.flat().map((member) => member.rateHz));
  const rate = rates.values().next().value;
  if (rates.size === 1 && rate && Number.isFinite(rate) && rate > 0) {
    fields.push({
      id: "rate",
      label: l("Sample rate", "采样率"),
      value: rate >= 1000 ? rate / 1000 + " kS/s" : rate + " S/s",
    });
  }
  return capturePlots(
    store,
    trackName || l("Timeline", "波形"),
    tracks.map((track, i) => ({
      plot: track.plot,
      track,
      legend: visible[i].map((member) => ({
        label: member.unit ? `${member.name} (${member.unit})` : member.name,
        color: colorOf(state, member),
      })),
    })),
    fields,
    tracks.some((track) => track.plot.rendersEnvelope)
      ? [l("Min/max envelope", "最小／最大值包络")]
      : [],
  );
}
