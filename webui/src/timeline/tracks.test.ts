import { afterEach, describe, expect, it, vi } from "vitest";
import type { QueryResult, SeriesInfo } from "../client";
import type { TimeSeriesLayer } from "./canvasPlot";
import { OFFLINE_DERIVED_ID_BASE } from "./derivedView";
import type { TrackRow } from "./state";
import { createTestState } from "./state.fixture";
import { applyCachedWaveforms, drawQueryResult, drawStreamFrame } from "./tracks";

function installFakeDom() {
  const origDoc = globalThis.document;
  const fakeDoc = {
    getElementById: () => null,
    querySelectorAll: () => [],
  };
  Object.defineProperty(globalThis, "document", { value: fakeDoc, configurable: true });
  return () => {
    Object.defineProperty(globalThis, "document", { value: origDoc, configurable: true });
  };
}

function makeTrack(members: SeriesInfo[]): { track: TrackRow; rendered: TimeSeriesLayer[][] } {
  const rendered: TimeSeriesLayer[][] = [];
  const plot = {
    bbox: { left: 0, top: 0, width: 400, height: 120 },
    width: 400,
    scales: { x: { min: 0, max: 10 }, y: { min: -1, max: 1 } },
    renderTimeDomain: vi.fn((opts: { series: readonly TimeSeriesLayer[] }) => {
      rendered.push([...opts.series]);
      return { yMin: 0, yMax: 30, autoYCache: null };
    }),
    setYScale: vi.fn(),
  };
  const canvas = {
    width: 400,
    height: 120,
    getContext: () => null,
  };
  const track = {
    name: "default",
    members,
    plot,
    overlayCanvas: canvas,
    overRect: null,
    element: {},
    legendEl: {},
    plotEl: {},
    canvasWrap: {},
    legendSignals: new Map(),
    legendValues: new Map(),
    legendCards: new Map(),
    yAutoBtn: {},
    yRangeWrap: {},
    yMinInput: {},
    yMaxInput: {},
    heightPx: 160,
    renderedHeightPx: 160,
    autoYCache: null,
  } as unknown as TrackRow;
  return { track, rendered };
}

describe("tracks offline derived composition across Stream, Raw, LOD, and cached paths", () => {
  let restoreDom: (() => void) | undefined;
  afterEach(() => {
    restoreDom?.();
    restoreDom = undefined;
  });

  it("composes mounted offline derived waveforms with live server series in all 4 render paths", () => {
    restoreDom = installFakeDom();
    const state = createTestState();
    state.division = 1;
    state.viewEnd = 10;

    const liveSeries: SeriesInfo = {
      seriesId: 1,
      name: "sim.iq",
      root: "sim.iq",
      mode: "external",
      actualMode: "external",
      rateHz: 1000,
      error: null,
      group: "default",
      color: "#00ff00",
    };
    const offlineSeries: SeriesInfo = {
      seriesId: OFFLINE_DERIVED_ID_BASE,
      name: "can.torque",
      root: "can.torque",
      mode: "derived",
      actualMode: "derived",
      rateHz: 0,
      error: null,
      group: "default",
      color: "#ff00ff",
    };
    state.series = [liveSeries, offlineSeries];
    state.streamBuffer.appendBatches([
      { seriesId: 1, ts: Float64Array.of(1, 5, 9), vs: Float64Array.of(1, 2, 3) },
    ]);
    state.streamBuffer.mountTrace(
      OFFLINE_DERIVED_ID_BASE,
      Float64Array.of(0.5, 5.5, 9.5),
      Float64Array.of(10, 20, 30),
    );

    const { track, rendered } = makeTrack([liveSeries, offlineSeries]);
    state.tracks = [track];

    // 1. drawStreamFrame composes live + offline
    drawStreamFrame(state);
    expect(rendered[0]).toHaveLength(2);
    expect(rendered[0][1].kind).toBe("raw");

    // 2. drawQueryResult Raw composes server raw + local offline trace
    const rawRes: QueryResult = {
      revision: 1,
      t0: 0,
      t1: 10e9,
      columns: 3,
      raw: true,
      rawXs: Float64Array.of(1, 5, 9),
      series: new Map([[1, { min: Float64Array.of(1, 2, 3), max: Float64Array.of(1, 2, 3) }]]),
    };
    drawQueryResult(state, rawRes, [1]);
    expect(rendered[1]).toHaveLength(2);
    expect(rendered[1].map((l) => l.color)).toEqual(["#00ff00", "#ff00ff"]);

    // 3. drawQueryResult LOD composes server LOD + local offline trace
    const lodRes: QueryResult = {
      revision: 2,
      t0: 0,
      t1: 10e9,
      columns: 2,
      raw: false,
      series: new Map([[1, { min: Float64Array.of(1, 2), max: Float64Array.of(2, 3) }]]),
    };
    drawQueryResult(state, lodRes, [1]);
    expect(rendered[2]).toHaveLength(2);
    expect(rendered[2].map((l) => l.kind)).toEqual(["lod", "raw"]);

    // 4. applyCachedWaveforms preserves offline trace on cached redraw
    applyCachedWaveforms(state);
    expect(rendered[3]).toHaveLength(2);
    expect(rendered[3].map((l) => l.kind)).toEqual(["lod", "raw"]);
  });
});
