import { describe, expect, it } from "vitest";
import type { OperatorResult } from "./analysis/model";
import {
  buildLiveDerivedOverlay,
  buildOfflineDerivedOverlay,
  clearOfflineDerivedFromTimeline,
  mountOfflineDerivedOnTimeline,
  nearestTableRowIndex,
  OFFLINE_DERIVED_ID_BASE,
} from "./derivedView";
import { isPluginRpcAllowed } from "./plugins/permissions";
import { createTestState } from "./state.fixture";

function sampleOperatorResult(): OperatorResult {
  return {
    cacheHit: true,
    derived: {
      runId: "run_12345678",
      waveforms: [
        {
          id: "can.torque_nm",
          name: "CAN Torque",
          unit: "Nm",
          points: [
            { tNs: 1_000_000_000, value: 1.5, clockEpoch: 0 },
            { tNs: 1_010_000_000, value: null, clockEpoch: 0 },
            { tNs: 1_020_000_000, value: 3.25, clockEpoch: 0 },
          ],
        },
      ],
      tables: [
        {
          id: "can.frames",
          name: "CAN Frames",
          columns: ["canId", "torque"],
          rows: [
            { tNs: 1_000_000_000, cells: { canId: "0x201", torque: 1.5 } },
            { tNs: 1_020_000_000, cells: { canId: "0x201", torque: 3.25 } },
          ],
        },
      ],
      spans: [
        {
          id: "span-1",
          startNs: 1_010_000_000,
          endNs: 1_020_000_000,
          label: "Overcurrent",
          detail: "iq > 15 A",
          severity: "error",
        },
      ],
      diagnostics: [
        {
          id: "diag-1",
          title: "CAN Checksum OK",
          summary: "2 valid frames",
          severity: "info",
          note: "Read-only summary",
        },
      ],
      warnings: [],
    },
  };
}

describe("derivedView main timeline integration", () => {
  it("normalizes offline operator waveforms, spans, tables, and diagnostics onto Timeline seconds", () => {
    const built = buildOfflineDerivedOverlay(sampleOperatorResult());
    expect(built.overlay.source).toBe("offline");
    expect(built.overlay.cacheHit).toBe(true);
    expect(built.traces).toHaveLength(1);
    expect(built.traces[0].series.seriesId).toBe(OFFLINE_DERIVED_ID_BASE);
    expect(built.traces[0].series.actualMode).toBe("derived");
    expect(Array.from(built.traces[0].ts)).toEqual([0, 0.01, 0.02]);
    expect(Number.isNaN(built.traces[0].vs[1])).toBe(true);
    expect(built.overlay.spans[0]).toMatchObject({
      startSec: 0.01,
      endSec: 0.02,
      severity: "error",
    });
    expect(built.overlay.tables[0].rows[1].tSec).toBeCloseTo(0.02, 9);
  });

  it("mounts and cleanly unmounts offline derived waveforms on TimelineState", () => {
    const state = createTestState();
    const bounds = mountOfflineDerivedOnTimeline(state, sampleOperatorResult());
    expect(bounds.minSec).toBe(0);
    expect(bounds.maxSec).toBeCloseTo(0.02, 9);
    expect(state.series.some((s) => s.seriesId === OFFLINE_DERIVED_ID_BASE)).toBe(true);
    expect(state.streamBuffer.canServe([OFFLINE_DERIVED_ID_BASE], 0, 0)).toBe(true);

    clearOfflineDerivedFromTimeline(state);
    expect(state.derivedOverlay).toBeNull();
    expect(state.series).toHaveLength(0);
  });

  it("preserves the run origin and diagnostic times even when the first output is delayed", () => {
    const result = sampleOperatorResult();
    result.originNs = 0;
    result.derived.diagnostics[0].tNs = 2_000_000_000;
    const built = buildOfflineDerivedOverlay(result);
    expect(built.traces[0].ts[0]).toBe(1);
    expect(built.overlay.diagnostics[0].tSec).toBe(2);
    expect(built.maxSec).toBe(2);
  });

  it("merges live operator overlays with tentative/late/skipped provenance", () => {
    const live = buildLiveDerivedOverlay(
      [
        {
          operatorId: "com.test.can",
          tentative: true,
          lateArrivals: 2,
          subscriberSkipped: 5,
          spans: [
            {
              id: "s1",
              startNs: 2_000_000_000,
              endNs: 2_005_000_000,
              label: "Spike",
              detail: "iq high",
              severity: "warn",
            },
          ],
          tables: [],
          diagnostics: [
            {
              id: "d1",
              title: "Live stats",
              summary: "1 frame",
              severity: "info",
              tNs: 2_000_000_000,
              note: "tentative",
            },
          ],
          warnings: ["late sample dropped"],
        },
      ],
      1_000_000_000,
    );
    expect(live).not.toBeNull();
    expect(live?.tentative).toBe(true);
    expect(live?.lateArrivals).toBe(2);
    expect(live?.subscriberSkipped).toBe(5);
    expect(live?.spans[0].startSec).toBeCloseTo(1.0, 9);
    expect(live?.diagnostics[0].tSec).toBeCloseTo(1.0, 9);
  });

  it("finds nearest table row for bidirectional cursor sync", () => {
    const rows = [{ tSec: 0.1 }, { tSec: 0.25 }, { tSec: 0.9 }];
    expect(nearestTableRowIndex(rows, null)).toBe(-1);
    expect(nearestTableRowIndex(rows, 0.0)).toBe(0);
    expect(nearestTableRowIndex(rows, 0.22)).toBe(1);
    expect(nearestTableRowIndex(rows, 0.7)).toBe(2);
  });

  it("enforces sandboxed plugin iframe RPC whitelist", () => {
    expect(isPluginRpcAllowed("timeline.list", ["timeline.list", "source.list"])).toBe(true);
    expect(isPluginRpcAllowed("control.request", ["timeline.list"])).toBe(false);
    expect(isPluginRpcAllowed("control.request", ["control.request"])).toBe(false);
    expect(isPluginRpcAllowed("", ["timeline.list"])).toBe(false);
  });

  it("preserves nanosecond precision via tRelNs on Unix-epoch timestamps and exposes evidence", () => {
    const epochOrigin = 1_798_547_921_000_000_000;
    const res = sampleOperatorResult();
    res.originNs = epochOrigin;
    res.derived.waveforms[0].points = [
      { tNs: epochOrigin, tRelNs: 100, value: 1.0, clockEpoch: 0 },
      { tNs: epochOrigin, tRelNs: 200, value: 2.0, clockEpoch: 0 },
    ];
    res.derived.spans[0].startRelNs = 100;
    res.derived.spans[0].endRelNs = 200;
    res.derived.diagnostics[0].tNs = epochOrigin;
    res.derived.diagnostics[0].tRelNs = 150;
    res.derived.diagnostics[0].metrics = { frames: 2 };
    res.derived.diagnostics[0].evidence = [{ sourceSeq: 7 }];

    const built = buildOfflineDerivedOverlay(res);
    expect(built.traces[0].ts[1]).toBeGreaterThan(built.traces[0].ts[0]);
    expect(built.traces[0].ts[0]).toBeCloseTo(100e-9, 12);
    expect(built.traces[0].ts[1]).toBeCloseTo(200e-9, 12);
    expect(built.overlay.spans[0].startSec).toBeCloseTo(100e-9, 12);
    expect(built.overlay.diagnostics[0].tSec).toBeCloseTo(150e-9, 12);
    expect(built.overlay.diagnostics[0].metrics).toEqual({ frames: 2 });
    expect(built.overlay.diagnostics[0].evidence).toEqual([{ sourceSeq: 7 }]);
  });
});
