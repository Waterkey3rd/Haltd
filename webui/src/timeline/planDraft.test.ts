import { afterEach, expect, it, vi } from "vitest";
import { Client } from "../client";
import { editDraft } from "./planDraft";
import { createTestState } from "./state.fixture";

afterEach(() => {
  vi.restoreAllMocks();
  vi.unstubAllGlobals();
});

function setup() {
  vi.stubGlobal("document", { getElementById: () => null });
  const client = new Client();
  vi.spyOn(client, "channel", "get").mockReturnValue("v2");
  return { client, call: vi.spyOn(client, "call"), state: createTestState() };
}

const signals = [
  { expr: "a", group: "old" },
  { expr: "b" },
  { expr: "a", mode: "poll", group: "G", color: "#abc" },
];

it.each([0, 500])("builds ordered, deduplicated draft rows at %i Hz", async (rate) => {
  const { client, call, state } = setup();
  call.mockResolvedValue({
    status: "admitted",
    plan: { signals: [{ expr: "a", actualRateHz: 40 }] },
  });
  const rows = await editDraft(client, state, signals, rate);
  const actualMode = rate === 0 ? "off" : "none";
  expect(rows).toEqual([
    {
      seriesId: -1,
      name: "a",
      root: "a",
      mode: "poll",
      actualMode,
      rateHz: rate === 0 ? 0 : 40,
      group: "G",
      color: "#abc",
      error: null,
    },
    {
      seriesId: -2,
      name: "b",
      root: "b",
      mode: "auto",
      actualMode,
      rateHz: 0,
      group: null,
      color: null,
      error: null,
    },
  ]);
  expect(state.planDraft).toBe(rows);
  expect(state.sampleRateHz).toBe(rate);
  expect(state.previewBusy).toBe(false);
  expect(call.mock.calls.map(([method]) => method)).toEqual(rate === 0 ? [] : ["plan.admit"]);
});

it("pauses live series via the backend, but clears an empty plan even at zero Hz", async () => {
  const { client, call, state } = setup();
  const draft = await editDraft(client, state, signals, 0);
  state.lastConnectedTarget = true;
  state.series = [{ ...draft[0], seriesId: 0 }];
  const live = { series: state.series, rate: { rateHz: 0 } };
  call.mockResolvedValue(live);
  expect(await editDraft(client, state, signals, 0)).toBe(live.series);
  expect(await editDraft(client, state, [], 0, true)).toEqual([]);
  expect(state.planDraft).toEqual([]);
  expect(call.mock.calls).toEqual([
    ["plan.apply", { rateHz: 0 }],
    ["plan.apply", { clear: true, clearRtt: true }],
  ]);
});

it("ignores a stale admission and refuses a concurrent edit without another RPC", async () => {
  const { client, call, state } = setup();
  const original = await editDraft(client, state, signals, 0);
  call.mockResolvedValue({ status: "admitted", plan: { signals: [] } });
  const pending = editDraft(client, state, signals, 500);
  const concurrent = editDraft(client, state, signals, 100);
  state.previewRunId = "new-run";
  await Promise.all([expect(pending).rejects.toThrow(), expect(concurrent).rejects.toThrow()]);
  expect(call).toHaveBeenCalledTimes(1);
  expect(state.planDraft).toBe(original);
  expect(state.sampleRateHz).toBe(0);
  expect(state.previewBusy).toBe(false);
});
