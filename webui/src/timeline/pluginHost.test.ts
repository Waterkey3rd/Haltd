import { describe, expect, it, vi } from "vitest";
import type { Client } from "../client";
import {
  attachPluginIframeBridge,
  buildHostContextSnapshot,
  offlineSpectrum,
  PluginDrawerHost,
  type PluginUiEntry,
} from "./pluginHost";
import { createTestState } from "./state.fixture";

describe("pluginHost context snapshot and iframe bridge", () => {
  it("sends only offline points in the half-open FFT range and restores the local ID", async () => {
    const state = createTestState();
    state.streamBuffer.mountTrace(-1000, Float64Array.of(0, 1, 2), Float64Array.of(5, 6, 7));
    const call = vi.fn().mockResolvedValue({ seriesId: 0 });
    const result = await offlineSpectrum(
      { call } as unknown as Client,
      { seriesId: -1000, t0: 1e9, t1: 2e9 },
      state.streamBuffer,
    );
    expect(call).toHaveBeenCalledWith("analysis.spectrum", {
      seriesId: 0,
      t0: 1e9,
      t1: 2e9,
      offlineSamples: [[1e9, 6]],
    });
    expect(result.seriesId).toBe(-1000);
  });

  it("builds a host context snapshot excluding inactive series", () => {
    const state = createTestState();
    state.division = 0.2;
    state.viewEnd = 10;
    state.cursorA = 8.5;
    state.cursorB = 9.5;
    state.sampleCursor = 9.0;
    state.selectedSeriesId = 2;
    state.series = [
      {
        seriesId: 1,
        name: "inactive",
        root: "inactive",
        mode: "auto",
        actualMode: "none",
        rateHz: 0,
        error: "err",
        group: null,
        color: null,
      },
      {
        seriesId: 2,
        name: "motor.iq",
        root: "motor.iq",
        mode: "hss",
        actualMode: "hss",
        rateHz: 1000,
        error: null,
        group: null,
        color: null,
      },
    ];

    const snap = buildHostContextSnapshot(state, "cursors", "zh-CN", "dark", { "--bg": "#111" });
    expect(snap.type).toBe("haltd:context");
    expect(snap.locale).toBe("zh-CN");
    expect(snap.series.map((s) => s.name)).toEqual(["motor.iq"]);
    expect(snap.selectedSeriesId).toBe(2);
    expect(snap.viewRange.t1Sec).toBe(10);
    expect(snap.viewRange.t0Sec).toBeCloseTo(8, 5);
    expect(snap.cursors).toEqual({ sSec: 9.0, aSec: 8.5, bSec: 9.5 });
  });

  it("enforces RPC whitelist, sends context on ready, and dispatches jump actions", async () => {
    const posted: unknown[] = [];
    const fakeWindow = {
      postMessage: (msg: unknown) => {
        posted.push(msg);
      },
    } as unknown as Window;
    const iframe = { contentWindow: fakeWindow } as HTMLIFrameElement;

    const callMock = vi.fn().mockResolvedValue({ ok: 1 });
    const client = { call: callMock } as unknown as Client;
    const panel: PluginUiEntry = {
      id: "haltd.builtin.fft",
      title: "FFT",
      uiUrl: "/plugins/haltd.builtin.fft/ui/",
      slot: "drawer",
      allowedRpcs: ["analysis.spectrum"],
    };
    const state = createTestState();
    const jumpToTime = vi.fn();
    const focusSpan = vi.fn();

    const listeners: Array<(ev: MessageEvent) => void> = [];
    const origWindow = globalThis.window;
    const fakeGlobal = {
      addEventListener: (_type: string, fn: (ev: MessageEvent) => void) => listeners.push(fn),
      removeEventListener: (_type: string, fn: (ev: MessageEvent) => void) => {
        const idx = listeners.indexOf(fn);
        if (idx >= 0) listeners.splice(idx, 1);
      },
    };
    Object.defineProperty(globalThis, "window", { value: fakeGlobal, configurable: true });

    try {
      const dispose = attachPluginIframeBridge(
        iframe,
        panel,
        client,
        (reason) => buildHostContextSnapshot(state, reason, "en", "dark", {}),
        { jumpToTime, focusSpan },
      );

      // 1. Ready handshake delivers context snapshot.
      listeners[0]({ source: fakeWindow, data: { type: "haltd:ready" } } as MessageEvent);
      expect((posted[0] as { type: string }).type).toBe("haltd:context");

      // 2. Disallowed RPC is blocked before touching client.call.
      await listeners[0]({
        source: fakeWindow,
        data: { id: 1, method: "control.request", params: {} },
      } as MessageEvent);
      expect(callMock).not.toHaveBeenCalled();
      expect((posted[1] as { error: string }).error).toContain("not declared");

      // 3. Allowed RPC is forwarded with server-enforced `_uiPluginId` (stripping any `_pluginToken`).
      await listeners[0]({
        source: fakeWindow,
        data: {
          id: 2,
          method: "analysis.spectrum",
          params: { seriesId: 1, _pluginToken: "forged" },
        },
      } as MessageEvent);
      expect(callMock).toHaveBeenCalledWith("analysis.spectrum", {
        seriesId: 1,
        _uiPluginId: "haltd.builtin.fft",
      });
      expect(posted[2]).toEqual({ id: 2, result: { ok: 1 } });

      // 4. Bidirectional navigation & contribution messages validate finite numbers.
      listeners[0]({
        source: fakeWindow,
        data: { type: "haltd:action", action: "jumpToTime", tSec: 1.25 },
      } as MessageEvent);
      listeners[0]({
        source: fakeWindow,
        data: { type: "haltd:action", action: "focusSpan", startSec: 2, endSec: 4 },
      } as MessageEvent);
      listeners[0]({
        source: fakeWindow,
        data: { type: "haltd:contribute", statusItems: [{ id: "s1", text: "OK" }] },
      } as MessageEvent);
      expect(jumpToTime).toHaveBeenCalledWith(1.25);
      expect(focusSpan).toHaveBeenCalledWith(2, 4);

      dispose();
      expect(listeners).toHaveLength(0);
    } finally {
      Object.defineProperty(globalThis, "window", { value: origWindow, configurable: true });
    }
  });

  it("hides inactive drawer iframes and unmounts removed panels cleanly", () => {
    interface FakeEl {
      tagName: string;
      className: string;
      title: string;
      src: string;
      hidden: boolean;
      textContent: string;
      dataset: Record<string, string>;
      children: FakeEl[];
      contentWindow: { postMessage: ReturnType<typeof vi.fn> };
      setAttribute: (k: string, v: string) => void;
      getAttribute: (k: string) => string | null;
      addEventListener: ReturnType<typeof vi.fn>;
      append: (...nodes: FakeEl[]) => void;
      replaceChildren: (...nodes: FakeEl[]) => void;
      remove: () => void;
      querySelectorAll: () => FakeEl[];
      removed: boolean;
    }

    const makeEl = (tag: string): FakeEl => {
      const attrs = new Map<string, string>();
      const children: FakeEl[] = [];
      const el: FakeEl = {
        tagName: tag.toUpperCase(),
        className: "",
        title: "",
        src: "",
        hidden: false,
        textContent: "",
        dataset: {},
        children,
        contentWindow: { postMessage: vi.fn() },
        setAttribute: (k: string, v: string) => {
          attrs.set(k, v);
        },
        getAttribute: (k: string) => attrs.get(k) ?? null,
        addEventListener: vi.fn(),
        append: (...nodes: FakeEl[]) => {
          children.push(...nodes);
        },
        replaceChildren: (...nodes: FakeEl[]) => {
          children.length = 0;
          children.push(...nodes);
        },
        remove: () => {
          el.removed = true;
        },
        querySelectorAll: () => children,
        removed: false,
      };
      return el;
    };

    const origDoc = globalThis.document;
    const origWin = globalThis.window;
    const tabsHost = makeEl("div");
    const paneHost = makeEl("div");
    const listeners: unknown[] = [];
    Object.defineProperty(globalThis, "document", {
      value: { createElement: (tag: string) => makeEl(tag), documentElement: { dataset: {} } },
      configurable: true,
    });
    Object.defineProperty(globalThis, "window", {
      value: {
        addEventListener: (_: string, fn: unknown) => listeners.push(fn),
        removeEventListener: (_: string, fn: unknown) => {
          const i = listeners.indexOf(fn);
          if (i >= 0) listeners.splice(i, 1);
        },
      },
      configurable: true,
    });

    try {
      const state = createTestState();
      const onClose = vi.fn();
      const host = new PluginDrawerHost(
        { call: vi.fn() } as unknown as Client,
        state,
        { jumpToTime: vi.fn(), focusSpan: vi.fn() },
        vi.fn(),
        onClose,
        tabsHost as unknown as HTMLElement,
        paneHost as unknown as HTMLElement,
      );
      const fft: PluginUiEntry = {
        id: "haltd.builtin.fft",
        title: "FFT",
        uiUrl: "/plugins/haltd.builtin.fft/ui/",
        slot: "drawer",
        allowedRpcs: ["analysis.spectrum"],
      };
      const spec: PluginUiEntry = {
        id: "com.demo.spec",
        title: "Spec",
        uiUrl: "/plugins/com.demo.spec/ui/",
        slot: "drawer",
        allowedRpcs: ["timeline.query"],
      };

      host.syncPanels([fft, spec]);
      host.setActivePlugin(fft.id);
      host.setActivePlugin(spec.id);
      expect(paneHost.children).toHaveLength(2);
      expect(paneHost.children[0].hidden).toBe(true);
      expect(paneHost.children[1].hidden).toBe(false);

      // Removing active plugin disposes listener, removes iframe, and closes drawer.
      host.syncPanels([fft]);
      expect(paneHost.children[1].removed).toBe(true);
      expect(listeners).toHaveLength(1);
      expect(onClose).toHaveBeenCalledWith(spec.id);
    } finally {
      Object.defineProperty(globalThis, "document", { value: origDoc, configurable: true });
      Object.defineProperty(globalThis, "window", { value: origWin, configurable: true });
    }
  });
});
