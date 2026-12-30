import { effect, signal } from "@preact/signals";
import { describe, expect, it, vi } from "vitest";
import type { Client } from "../../client";
import { createTestState } from "../state.fixture";
import { PluginExtensionLoader } from "./loader";
import { drawPluginAnnotations } from "./pluginAnnotations";
import { sanitizePluginContribution, UiExtensionRegistry } from "./registry";

describe("UiExtensionRegistry & Plugin Bridge v2", () => {
  it("sanitizes untrusted haltd:contribute payloads and enforces caps and valid primitives", () => {
    const clean = sanitizePluginContribution({
      commands: [
        { id: "run", label: "Decode Frame", detail: "CAN", openPlugin: true },
        { id: "", label: "Invalid empty id" },
      ],
      capsuleActions: [{ id: "cap1", label: "FFT Peak", primary: true }],
      contextMenuItems: [{ id: "ctx1", label: "Inspect", requireSignal: true }],
      toolbarActions: [{ id: "tb1", label: "Limits", slot: "primary", active: true }],
      statusItems: [{ id: "st1", text: "UART 115200", tone: "ok", commandId: "run" }],
      annotations: [
        { kind: "hline", yValue: 12, label: "OCP", color: "#ff4444", dashed: true },
        { kind: "hline", yValue: Number.NaN, label: "Bad NaN" },
        { kind: "vline", tSec: 2.5, color: "javascript:alert(1)" },
        { kind: "region", startSec: 1, endSec: 2, severity: "warn" },
        { kind: "bogus", tSec: 1 },
      ],
      signalDecorations: [
        { match: "motor.i*", unit: "A", precision: 3, badge: "FOC", badgeTone: "info" },
        { match: "bad.prec", precision: 99 },
      ],
    });

    expect(clean.commands).toHaveLength(1);
    expect(clean.capsuleActions).toHaveLength(1);
    expect(clean.contextMenuItems).toHaveLength(1);
    expect(clean.toolbarActions?.[0]).toMatchObject({ slot: "primary", active: true });
    expect(clean.statusItems?.[0]).toMatchObject({ tone: "ok", commandId: "run" });
    expect(clean.annotations).toHaveLength(3);
    expect(clean.annotations?.[1].color).toBeUndefined();
    expect(clean.signalDecorations?.[0]).toMatchObject({ unit: "A", precision: 3, badge: "FOC" });
    expect(clean.signalDecorations?.[1].precision).toBe(8);
  });

  it("registers, dispatches, matches decorations, merges canvas theme patches, and clears cleanly", async () => {
    const reg = new UiExtensionRegistry();
    const overlayCb = vi.fn();
    const themeCb = vi.fn();
    reg.onOverlaysChanged(overlayCb);
    reg.onThemeChanged(themeCb);

    const dispatch = vi.fn();
    reg.applySandboxedContribution(
      "com.demo.can",
      "CAN Decoder",
      {
        commands: [{ id: "jump", label: "Jump Next Error", openPlugin: true }],
        capsuleActions: [{ id: "decode", label: "Decode", openPlugin: true }],
        contextMenuItems: [{ id: "ctx", label: "Show CAN ID", requireSignal: true }],
        statusItems: [{ id: "bus", text: "CAN 500k", tone: "ok", commandId: "jump" }],
        annotations: [{ kind: "hline", yValue: 5, label: "Max" }],
        signalDecorations: [{ match: "can.*", unit: "Nm", precision: 2 }],
      },
      dispatch,
    );

    expect(overlayCb).toHaveBeenCalledTimes(1);
    expect(await reg.executeCommand("com.demo.can:jump")).toBe(true);
    expect(dispatch).toHaveBeenCalledWith("com.demo.can", "jump", undefined, true);

    const rangeCtx = { t0Sec: 1, t1Sec: 2, seriesId: 3, seriesName: "can.tq", trackName: "FOC" };
    reg.getCapsuleActions(rangeCtx)[0].run(rangeCtx);
    expect(dispatch).toHaveBeenLastCalledWith("com.demo.can", "decode", { range: rangeCtx }, true);

    expect(reg.getContextMenuItems({ trackName: "FOC", tSec: 1.5 })).toHaveLength(0);
    expect(
      reg.getContextMenuItems({
        trackName: "FOC",
        tSec: 1.5,
        signal: { seriesId: 3, name: "can.tq" } as never,
      }),
    ).toHaveLength(1);

    expect(reg.matchSignalDecoration("can.torque")).toMatchObject({ unit: "Nm", precision: 2 });
    expect(reg.matchSignalDecoration("other.sig")).toBeNull();

    reg.setCanvasThemePatch("com.demo.can", { bg: "#050510", palette: ["#00ffff"] });
    expect(themeCb).toHaveBeenCalledTimes(1);
    const base = createTestState().canvasTheme;
    const patched = reg.applyCanvasThemePatches(base);
    expect(patched.bg).toBe("#050510");
    expect(patched.palette).toEqual(["#00ffff"]);

    reg.clearPlugin("com.demo.can");
    expect(reg.getCommands()).toHaveLength(0);
    expect(reg.getAnnotations()).toHaveLength(0);
    expect(reg.applyCanvasThemePatches(base).bg).toBe(base.bg);
  });

  it("renders hline, vline, and region annotations onto Canvas2D without errors", () => {
    const state = createTestState();
    const ops: string[] = [];
    const ctx = {
      save: () => ops.push("save"),
      restore: () => ops.push("restore"),
      setLineDash: () => ops.push("dash"),
      beginPath: () => ops.push("begin"),
      moveTo: () => ops.push("move"),
      lineTo: () => ops.push("line"),
      stroke: () => ops.push("stroke"),
      fillRect: () => ops.push("fillRect"),
      strokeStyle: "",
      fillStyle: "",
      lineWidth: 1,
      globalAlpha: 1,
    } as unknown as CanvasRenderingContext2D;
    const drawBadge = vi.fn();

    drawPluginAnnotations(
      {
        ctx,
        state,
        track: { name: "FOC", members: [{ name: "motor.iq" }] } as never,
        xMin: 0,
        xMax: 10,
        left: 56,
        top: 6,
        width: 400,
        height: 150,
        dpr: 1,
        toX: (t) => 56 + t * 40,
        toY: (v) => 80 - v * 2,
        drawBadge,
      },
      [
        { kind: "hline", series: "motor.iq", yValue: 10, label: "Limit" },
        { kind: "vline", tSec: 4, label: "Trig" },
        { kind: "span", startSec: 2, endSec: 6, label: "Burst", severity: "warn" },
        { kind: "hline", track: "OTHER", yValue: 10, label: "Skipped" },
      ],
    );

    expect(drawBadge).toHaveBeenCalledTimes(3);
    expect(ops.filter((o) => o === "stroke")).toHaveLength(2);
    expect(ops.filter((o) => o === "fillRect")).toHaveLength(2);
  });

  it("loads and hot-unloads trusted ES module extensions with RPC allowlist enforcement", async () => {
    const state = createTestState();
    const reg = new UiExtensionRegistry();
    const call = vi.fn(async () => ({ ok: true }));
    const cleanup = vi.fn();
    const importer = vi.fn(async () => ({
      activate: (
        ctx: Parameters<NonNullable<import("./loader").PluginExtensionModule["activate"]>>[0],
      ) => {
        ctx.registerExtension({
          id: "status",
          statusItems: [{ id: "theme", text: () => "Neon Theme", tone: "info" }],
        });
        ctx.theme.setCanvasThemePatch({ bg: "#101020" });
        void ctx.rpc("timeline.list").catch(() => undefined);
        void ctx.rpc("control.request").catch(() => undefined);
        return cleanup;
      },
    }));

    const loader = new PluginExtensionLoader(
      { call } as unknown as Client,
      state,
      reg,
      {
        getContext: () => ({}) as never,
        jumpToTime: vi.fn(),
        focusSpan: vi.fn(),
        setCursors: vi.fn(),
        selectSeries: vi.fn(),
        openDrawer: vi.fn(),
        openSurface: vi.fn(),
        setStatusNotice: vi.fn(),
      },
      importer,
    );

    loader.sync([
      {
        id: "com.demo.theme",
        title: "Neon Theme",
        uiUrl: "",
        slot: "dialog",
        allowedRpcs: ["timeline.list"],
        extensionUrl: "/plugins/com.demo.theme/ui/ext.mjs",
        trustDigest: "abc123",
      },
    ]);
    await Promise.resolve();
    await Promise.resolve();

    expect(importer).toHaveBeenCalledWith("/plugins/com.demo.theme/ui/ext.mjs?v=abc123");
    expect(reg.getStatusItems()).toHaveLength(1);
    expect(call).toHaveBeenCalledTimes(1);
    expect(call).toHaveBeenCalledWith("timeline.list", { _uiPluginId: "com.demo.theme" });

    // Removing the plugin invokes cleanup and removes all contributions and theme patches.
    loader.sync([]);
    expect(cleanup).toHaveBeenCalledTimes(1);
    expect(reg.getStatusItems()).toHaveLength(0);
    expect(reg.applyCanvasThemePatches(state.canvasTheme).bg).toBe(state.canvasTheme.bg);
  });

  it("does not trigger a signal cycle when registerExtension runs inside a Preact effect", () => {
    const reg = new UiExtensionRegistry();
    const source = signal(0);
    const dispose = effect(() => {
      const n = source.value;
      reg.registerExtension({
        id: "effect-sync",
        statusItems: [{ id: `s-${n}`, text: () => `tick ${n}` }],
      });
    });
    expect(reg.getStatusItems()[0].text()).toBe("tick 0");
    source.value = 1;
    expect(reg.getStatusItems()[0].text()).toBe("tick 1");
    dispose();
  });
});
