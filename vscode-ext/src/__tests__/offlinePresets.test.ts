import { strict as assert } from "node:assert";
import test from "node:test";
import {
  appendSignalsToActivePreset,
  listActivePresetSignals,
  parsePresetFile,
  removeSignalFromActivePreset,
} from "../offlinePresetsCore";

test("creates default preset, appends deduplicated HSS signals, and removes signals", () => {
  const empty = parsePresetFile(undefined);
  assert.equal(empty.version, 1);
  assert.equal(empty.activePreset, null);
  assert.deepEqual(empty.presets, []);

  const step1 = appendSignalsToActivePreset(empty, ["g_pid.kp", "g_pid.ki", "g_pid.kp"], "2026-12-05T10:00:00.000Z");
  assert.equal(step1.presetName, "default");
  assert.deepEqual(step1.added, ["g_pid.kp", "g_pid.ki"]);
  assert.deepEqual(step1.skipped, ["g_pid.kp"]);
  assert.equal(step1.file.activePreset, "default");
  assert.equal(step1.file.presets.length, 1);
  assert.deepEqual(step1.file.presets[0].signals, [
    { kind: "expr", expr: "g_pid.kp", mode: "hss", group: null, color: null, hidden: false },
    { kind: "expr", expr: "g_pid.ki", mode: "hss", group: null, color: null, hidden: false },
  ]);

  const listed = listActivePresetSignals(step1.file);
  assert.equal(listed.presetName, "default");
  assert.equal(listed.signals.length, 2);

  const removed = removeSignalFromActivePreset(step1.file, "g_pid.kp", "2026-12-05T10:05:00.000Z");
  assert.equal(removed.removed, true);
  assert.equal(removed.file.presets[0].signals.length, 1);
  assert.equal(removed.file.presets[0].signals[0].expr, "g_pid.ki");
  assert.equal(removed.file.presets[0].updatedAt, "2026-12-05T10:05:00.000Z");
});

test("appends to the currently activePreset rather than resetting to first preset", () => {
  const raw = JSON.stringify({
    version: 1,
    activePreset: "motor",
    presets: [
      {
        name: "idle",
        updatedAt: "2026-01-01T00:00:00Z",
        rateHz: null,
        division: null,
        splitLanes: false,
        showBands: true,
        signals: [],
        tracks: {},
      },
      {
        name: "motor",
        updatedAt: "2026-01-01T00:00:00Z",
        rateHz: 1000,
        division: 0.5,
        splitLanes: true,
        showBands: false,
        signals: [
          { kind: "expr", expr: "g_iq", mode: "hss", group: null, color: null, hidden: false },
        ],
        tracks: {},
      },
    ],
  });
  const parsed = parsePresetFile(raw);
  const next = appendSignalsToActivePreset(parsed, ["g_iq", "g_id"], "2026-12-05T11:00:00.000Z");
  assert.equal(next.presetName, "motor");
  assert.deepEqual(next.added, ["g_id"]);
  assert.deepEqual(next.skipped, ["g_iq"]);
  assert.equal(next.file.presets[0].signals.length, 0);
  assert.equal(next.file.presets[1].signals.length, 2);
  assert.equal(next.file.presets[1].rateHz, 1000);
});
