import { describe, expect, it } from "vitest";
import { detectLogLevel, explainRttError, filterLogLines, stripAnsi } from "./filters";
import { LineRing } from "./lineRing";

describe("LineRing multi-channel cache & reconnect dedup", () => {
  it("assembles partial chunks across UTF-8 bytes and bounds max lines", () => {
    const ring = new LineRing(3);
    const enc = new TextEncoder();
    ring.appendBytes(enc.encode("line1\nli"), true, 100);
    expect(ring.snapshot().map((l) => l.plain)).toEqual(["line1", "li"]);
    ring.appendBytes(enc.encode("ne2\nline3\nline4\n"), false, 200);
    expect(ring.snapshot().map((l) => l.plain)).toEqual(["line2", "line3", "line4"]);
    expect(ring.unreadCount).toBe(3);
    ring.markRead();
    expect(ring.unreadCount).toBe(0);
  });

  it("deduplicates overlapping daemon replay after WebSocket reconnect", () => {
    const ring = new LineRing(100);
    ring.appendText("alpha\nbeta\ngamma\n", true, 10);
    ring.markReconnectPending();
    ring.appendText("beta\ngamma\ndelta\n", true, 20);
    expect(ring.snapshot().map((l) => l.plain)).toEqual(["alpha", "beta", "gamma", "delta"]);
  });

  it("exports plain text with ANSI stripped", () => {
    const ring = new LineRing(10);
    ring.appendText("\x1b[31m[ERR] fault\x1b[0m\n", true, 1000);
    expect(ring.exportPlainText(false)).toBe("[ERR] fault");
  });
});

describe("RTT log filters & level detection", () => {
  it("strips ANSI codes and detects E/W/I/D log levels", () => {
    expect(stripAnsi("\x1b[32m[INFO] ok\x1b[0m")).toBe("[INFO] ok");
    expect(detectLogLevel("[ERROR] bus fault")).toBe("error");
    expect(detectLogLevel("E (123) motor: overcurrent")).toBe("error");
    expect(detectLogLevel("[WARN] slow poll")).toBe("warn");
    expect(detectLogLevel("I main.c:12 boot")).toBe("info");
    expect(detectLogLevel("[DBG] tick=4")).toBe("debug");
    expect(detectLogLevel("plain telemetry line")).toBe("other");
  });

  it("filters by level, substring, and regex while reporting invalid regex", () => {
    const ring = new LineRing(20);
    ring.appendText("[ERR] motor overcurrent\n[INFO] motor ready\n[WARN] vbus low\n", true);
    const lines = ring.snapshot();

    expect(filterLogLines(lines, { level: "error", query: "", regex: false }).visible).toHaveLength(
      1,
    );
    expect(
      filterLogLines(lines, { level: "all", query: "motor", regex: false }).visible,
    ).toHaveLength(2);
    expect(
      filterLogLines(lines, { level: "all", query: "vbus\\s+low", regex: true }).visible,
    ).toHaveLength(1);
    const bad = filterLogLines(lines, { level: "all", query: "[unclosed", regex: true });
    expect(bad.regexError).toBeTruthy();
    expect(bad.visible).toHaveLength(0);
  });

  it("translates common RTT errors into actionable hints", () => {
    expect(explainRttError("control block not found", "error")).toContain("_SEGGER_RTT");
    expect(explainRttError("Unsupported: native RTT", "error")).toContain("RTT");
    expect(explainRttError(null, "idle", false)).toContain("F5");
    expect(explainRttError(null, "idle", true)).toContain("_SEGGER_RTT");
  });
});

it("does not splice partial UTF-8 or lines across gaps and source restarts", () => {
  const ring = new LineRing();
  ring.beginChunk(0n, 2, false);
  ring.appendBytes(new Uint8Array([65, 0xc3]), true);
  ring.beginChunk(8n, 1, false);
  ring.appendBytes(new Uint8Array([66]), true);
  expect(ring.exportPlainText()).toBe("B");
  ring.beginChunk(9n, 1, true);
  ring.appendBytes(new Uint8Array([67]), true);
  expect(ring.exportPlainText()).toBe("C");
});
