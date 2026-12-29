import { afterEach, describe, expect, it, vi } from "vitest";
import { type Client, EVENT_DISCONNECTED } from "../client";
import { createTestState } from "./state.fixture";
import { createStatusSync } from "./statusSync";

function installFakeDom() {
  const origDoc = globalThis.document;
  const fakeDoc = {
    hidden: false,
    getElementById: () => null,
    querySelectorAll: () => [],
  };
  Object.defineProperty(globalThis, "document", { value: fakeDoc, configurable: true });
  return () => {
    Object.defineProperty(globalThis, "document", { value: origDoc, configurable: true });
  };
}

function makeDeps(state: ReturnType<typeof createTestState>, connected: boolean) {
  const call = vi.fn(async (method: string) => {
    if (method === "session.status") return { nowNs: 5_000_000_000, connected };
    if (method === "timeline.rate") return { rateHz: 0, maxHz: 1000 };
    if (method === "run.status") return { active: false };
    if (method === "broker.status") return { phase: "idle", owner: null };
    if (method === "session.stats") return { hss: { records: 0, lost: 0, skipped: 0 } };
    return {};
  });
  const client = {
    channel: "v2",
    call,
  } as unknown as Client;
  const showSessionBanner = vi.fn();
  const ctrl = createStatusSync({
    client,
    state,
    getPendingOpenTarget: () => null,
    consumePendingOpenTarget: () => null,
    syncSourceDropdown: vi.fn(),
    refreshRecordingsList: vi.fn(async () => {}),
    showSessionBanner,
    openRecordingSource: vi.fn(async () => {}),
    loadSeries: vi.fn(async () => {}),
    requestRefresh: vi.fn(),
    resetStreamRenderEnd: vi.fn(),
    wakeScheduler: vi.fn(),
    openExportPopover: vi.fn(),
    refreshPresetsFromServer: vi.fn(async () => {}),
    renderRttSignals: vi.fn(),
  });
  ctrl.wireClientEvents();
  return { ctrl, client, showSessionBanner };
}

describe("statusSync probe-less follow and disconnect rules", () => {
  let restoreDom: (() => void) | undefined;
  afterEach(() => {
    restoreDom?.();
    restoreDom = undefined;
  });

  it("keeps probe-less external sources following across status polls and disconnect events", async () => {
    restoreDom = installFakeDom();
    const state = createTestState();
    state.followLive = true;
    state.lastConnectedTarget = false;
    state.series = [
      {
        seriesId: 10,
        name: "sim.iq",
        root: "sim.iq",
        mode: "external",
        actualMode: "external",
        rateHz: 0,
        error: null,
        group: null,
        color: null,
      },
    ];
    const { ctrl, client, showSessionBanner } = makeDeps(state, false);

    await ctrl.refreshStatus();
    expect(state.followLive).toBe(true);
    expect(showSessionBanner).not.toHaveBeenCalled();

    ctrl.applyEvent({ t: 6_000_000_000, kind: EVENT_DISCONNECTED, detail: {} });
    expect(state.followLive).toBe(true);

    client.onDisconnected?.({ reason: "probe unplugged" });
    expect(state.followLive).toBe(true);

    // Manual pause is preserved across subsequent disconnected polls.
    state.followLive = false;
    await ctrl.refreshStatus();
    expect(state.followLive).toBe(false);
  });

  it("stops following and warns when a hardware-only probe disconnects", async () => {
    restoreDom = installFakeDom();
    const state = createTestState();
    state.followLive = true;
    state.lastConnectedTarget = true;
    state.series = [
      {
        seriesId: 1,
        name: "hw.iq",
        root: "hw.iq",
        mode: "hss",
        actualMode: "hss",
        rateHz: 1000,
        error: null,
        group: null,
        color: null,
      },
    ];
    const { ctrl, showSessionBanner } = makeDeps(state, false);

    await ctrl.refreshStatus();
    expect(state.followLive).toBe(false);
    expect(showSessionBanner).toHaveBeenCalledTimes(1);
  });
});
