import { describe, expect, it } from "vitest";
import type { WatchRowNode } from "../../shared/liveWatchProtocol";
import {
  filterWatchRows,
  formatScalarValue,
  formatTooltip,
  groupBinary,
  isEditableExprRow,
  isLocalRow,
  isLocalsGroup,
  isRemovableRow,
  isWritableValueRow,
  parseBitWidth,
} from "./formatters";

function makeRow(overrides: Partial<WatchRowNode> = {}): WatchRowNode {
  return {
    id: 1,
    parent: null,
    key: "k1",
    depth: 0,
    name: "sig",
    expr: "g_sig",
    type: "uint32_t",
    expandable: false,
    expanded: false,
    writable: true,
    rateHz: 10,
    value: "0",
    rawHex: "0x00000000",
    scalarKind: "unsigned",
    size: 4,
    bitRange: null,
    address: "0x20000000",
    error: null,
    plottable: true,
    format: "default",
    prevValue: null,
    prevRawHex: null,
    lastChangedAtMs: null,
    elapsedMs: null,
    changedOnStop: false,
    watchpoint: null,
    ...overrides,
  };
}

describe("liveWatch formatters", () => {
  it("classifies watch, local, and group rows accurately", () => {
    const topWatch = makeRow({ id: 1, parent: null, writable: true });
    const childWatch = makeRow({ id: 2, parent: 1, writable: true, stale: true });
    const localsGroup = makeRow({ id: 3, rowKind: "localsGroup", writable: false });
    const localRow = makeRow({ id: 4, rowKind: "local", writable: true });

    expect(isLocalsGroup(localsGroup)).toBe(true);
    expect(isLocalRow(localRow)).toBe(true);
    expect(isEditableExprRow(topWatch)).toBe(true);
    expect(isEditableExprRow(childWatch)).toBe(false);
    expect(isRemovableRow(childWatch)).toBe(true);
    expect(isRemovableRow(localRow)).toBe(false);
    expect(isWritableValueRow(topWatch)).toBe(true);
    expect(isWritableValueRow(childWatch)).toBe(false);
    expect(isWritableValueRow(localRow)).toBe(true);
  });

  it("parses bit widths and formats scalars across integer, float, binary, and char modes", () => {
    expect(parseBitWidth(makeRow({ bitRange: "[7:4]" }))).toBe(4);
    expect(parseBitWidth(makeRow({ bitRange: "[3]" }))).toBe(1);
    expect(parseBitWidth(makeRow({ size: 2 }))).toBe(16);
    expect(parseBitWidth(makeRow({ size: 0 }))).toBe(8);
    expect(groupBinary("101")).toBe("0b0101");
    expect(groupBinary("11110000")).toBe("0b1111_0000");

    expect(formatScalarValue(makeRow({ error: "read fail", format: "hex" }))).toBe("read fail");
    expect(
      formatScalarValue(
        makeRow({
          value: "42",
          error: "expression evaluation timed out",
          origin: "live_ram",
          stale: true,
        }),
      ),
    ).toBe("42");
    expect(formatScalarValue(makeRow({ value: "42", format: "default" }))).toBe("42");
    expect(formatScalarValue(makeRow({ value: "fb", rawHex: "bad", format: "uint" }))).toBe("fb");
    expect(formatScalarValue(makeRow({ size: 1, rawHex: "0xff", format: "uint" }))).toBe("255");
    expect(formatScalarValue(makeRow({ size: 1, rawHex: "0xff", format: "dec" }))).toBe("-1");
    expect(formatScalarValue(makeRow({ size: 2, rawHex: "0x8000", format: "dec" }))).toBe("-32768");
    expect(formatScalarValue(makeRow({ bitRange: "[3:0]", rawHex: "0x0a", format: "hex" }))).toBe(
      "0xa",
    );
    expect(formatScalarValue(makeRow({ size: 1, rawHex: "0x0f", format: "bin" }))).toBe(
      "0b0000_1111",
    );
    expect(formatScalarValue(makeRow({ size: 4, rawHex: "0x4048f5c3", format: "float" }))).toBe(
      "3.14",
    );
    expect(formatScalarValue(makeRow({ size: 4, rawHex: "0x7f800000", format: "float" }))).toBe(
      "Infinity",
    );
    expect(
      formatScalarValue(makeRow({ size: 8, rawHex: "0x400921fb54442d18", format: "float" })),
    ).toBe("3.141592653589793");
    expect(formatScalarValue(makeRow({ size: 1, rawHex: "0x41", format: "char" }))).toBe("'A'");
    expect(formatScalarValue(makeRow({ size: 1, rawHex: "0x00", format: "char" }))).toBe("'\\0'");
    expect(formatScalarValue(makeRow({ size: 1, rawHex: "0x0a", format: "char" }))).toBe("'\\n'");
    expect(formatScalarValue(makeRow({ size: 1, rawHex: "0x1b", format: "char" }))).toBe("'\\x1b'");
    expect(formatScalarValue(makeRow({ size: 4, rawHex: "0x00090d42", format: "char" }))).toBe(
      '"B\\r\\t"',
    );
  });

  it("formats tooltips and filters rows while keeping matching ancestors and descendants", () => {
    const tip = formatTooltip(
      makeRow({
        expr: "motor.iq",
        type: "float",
        address: "0x20001000",
        bitRange: "[31:0]",
        rawHex: "0x3f800000",
        prevValue: "0.5",
        prevRawHex: "0x3f000000",
        value: "1.0",
        lastChangedAtMs: Date.now() - 1500,
        changedOnStop: true,
        error: "stale",
      }),
    );
    expect(tip).toMatch(/^motor\.iq/);
    expect(tip).toContain("Type: float");
    expect(tip).toContain("Address: 0x20001000[31:0]");
    expect(tip).toContain("Error: stale");

    const rows = [
      makeRow({ id: 1, parent: null, name: "motor", expr: "motor" }),
      makeRow({ id: 2, parent: 1, name: "iq", expr: "motor.iq", value: "1.2" }),
      makeRow({ id: 3, parent: 1, name: "id", expr: "motor.id", value: "0.0" }),
      makeRow({ id: 4, parent: null, name: "status", expr: "g_status" }),
    ];
    const byId = new Map(rows.map((r) => [r.id, r]));
    expect(filterWatchRows(rows, byId, "  ")).toHaveLength(4);
    expect(filterWatchRows(rows, byId, "iq").map((r) => r.id)).toEqual([1, 2, 3]);
  });
});
