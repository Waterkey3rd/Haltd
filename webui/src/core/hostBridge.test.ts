import { afterEach, describe, expect, it, vi } from "vitest";
import {
  isEmbeddedInIdeHost,
  openSourceInHost,
  pickPathInHost,
  runHostAction,
  subscribeHostCommands,
} from "./hostBridge";

afterEach(() => vi.unstubAllGlobals());

describe("Host Bridge Contract v1", () => {
  it("degrades cleanly when running standalone (window.parent === window)", async () => {
    const win = {
      addEventListener: vi.fn(),
      removeEventListener: vi.fn(),
      postMessage: vi.fn(),
    } as unknown as Window;
    (win as unknown as { parent: Window }).parent = win;
    vi.stubGlobal("window", win);

    expect(isEmbeddedInIdeHost()).toBe(false);
    expect(openSourceInHost("src/main.c", 12)).toBe(false);
    expect(runHostAction("buildAndReload")).toBe(false);
    await expect(pickPathInHost("elf")).resolves.toBeNull();
  });

  it("posts outbound host actions, resolves pickPath, and dispatches inbound commands when embedded", async () => {
    const posted: unknown[] = [];
    const listeners: Array<(ev: MessageEvent) => void> = [];
    const parent = { postMessage: (msg: unknown) => posted.push(msg) };
    const win = {
      parent,
      setTimeout: globalThis.setTimeout,
      clearTimeout: globalThis.clearTimeout,
      addEventListener: (_: string, fn: (ev: MessageEvent) => void) => listeners.push(fn),
      removeEventListener: (_: string, fn: (ev: MessageEvent) => void) => {
        const idx = listeners.indexOf(fn);
        if (idx >= 0) listeners.splice(idx, 1);
      },
    };
    vi.stubGlobal("window", win);

    expect(isEmbeddedInIdeHost()).toBe(true);
    expect(openSourceInHost("src/motor.c", 42)).toBe(true);
    expect(runHostAction("openYaml", { which: "project" })).toBe(true);
    expect(posted[0]).toEqual({ type: "haltd:open-source", file: "src/motor.c", line: 42 });
    expect(posted[1]).toEqual({
      type: "haltd:host-action",
      action: "openYaml",
      which: "project",
    });

    const pickPromise = pickPathInHost("elf");
    const req = posted[2] as { type: string; requestId: string; kind: string };
    expect(req.type).toBe("haltd:pick-path");
    expect(req.kind).toBe("elf");
    for (const fn of [...listeners]) {
      fn({
        data: { type: "haltd:pick-path-result", requestId: req.requestId, path: "build/app.elf" },
      } as MessageEvent);
    }
    await expect(pickPromise).resolves.toBe("build/app.elf");

    const received: unknown[] = [];
    const off = subscribeHostCommands((msg) => received.push(msg));
    for (const fn of [...listeners]) {
      fn({ data: { type: "haltd:watch-add", expr: "g_iq", reveal: true } } as MessageEvent);
      fn({ data: { type: "other:ignored" } } as MessageEvent);
    }
    expect(received).toEqual([{ type: "haltd:watch-add", expr: "g_iq", reveal: true }]);
    off();
  });
});
