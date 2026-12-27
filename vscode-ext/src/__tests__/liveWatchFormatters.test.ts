import { strict as assert } from "node:assert";
import test from "node:test";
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
} from "../../../webui/src/views/liveWatch/formatters";
import type { WatchRowNode } from "../shared/liveWatchProtocol";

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

test("row kind and editability predicates handle watch, local, and group rows", () => {
  const topWatch = makeRow({ id: 1, parent: null, writable: true });
  const childWatch = makeRow({ id: 2, parent: 1, writable: true, stale: true });
  const localsGroup = makeRow({ id: 3, rowKind: "localsGroup", writable: false });
  const localRow = makeRow({ id: 4, rowKind: "local", writable: true });

  assert.equal(isLocalsGroup(localsGroup), true);
  assert.equal(isLocalRow(localRow), true);

  assert.equal(isEditableExprRow(topWatch), true);
  assert.equal(isEditableExprRow(childWatch), false);
  assert.equal(isEditableExprRow(localsGroup), false);
  assert.equal(isEditableExprRow(localRow), false);

  assert.equal(isRemovableRow(childWatch), true);
  assert.equal(isRemovableRow(localsGroup), false);
  assert.equal(isRemovableRow(localRow), false);

  assert.equal(isWritableValueRow(topWatch), true);
  assert.equal(isWritableValueRow(childWatch), false);
  assert.equal(isWritableValueRow(localsGroup), false);
  assert.equal(isWritableValueRow(localRow), true);
});

test("parseBitWidth and groupBinary handle ranges, defaults, and nibble grouping", () => {
  assert.equal(parseBitWidth(makeRow({ bitRange: "[7:4]" })), 4);
  assert.equal(parseBitWidth(makeRow({ bitRange: "[3]" })), 1);
  assert.equal(parseBitWidth(makeRow({ size: 2 })), 16);
  assert.equal(parseBitWidth(makeRow({ size: 0 })), 8);
  assert.equal(parseBitWidth(makeRow({ size: 16 })), 64);

  assert.equal(groupBinary("101"), "0b0101");
  assert.equal(groupBinary("11110000"), "0b1111_0000");
});

test("formatScalarValue formats integers, floats, binary, chars, and fallbacks", () => {
  assert.equal(formatScalarValue(makeRow({ error: "read fail", format: "hex" })), "read fail");
  assert.equal(formatScalarValue(makeRow({ value: "42", format: "default" })), "42");
  assert.equal(
    formatScalarValue(makeRow({ value: "fallback", rawHex: "not-hex", format: "uint" })),
    "fallback",
  );

  assert.equal(formatScalarValue(makeRow({ size: 1, rawHex: "0xff", format: "uint" })), "255");
  assert.equal(formatScalarValue(makeRow({ size: 1, rawHex: "0xff", format: "dec" })), "-1");
  assert.equal(formatScalarValue(makeRow({ size: 2, rawHex: "0x8000", format: "dec" })), "-32768");
  assert.equal(
    formatScalarValue(makeRow({ bitRange: "[3:0]", rawHex: "0x0a", format: "hex" })),
    "0xa",
  );
  assert.equal(
    formatScalarValue(makeRow({ size: 1, rawHex: "0x0f", format: "bin" })),
    "0b0000_1111",
  );

  assert.equal(
    formatScalarValue(makeRow({ size: 4, rawHex: "0x4048f5c3", format: "float" })),
    "3.14",
  );
  assert.equal(
    formatScalarValue(makeRow({ size: 4, rawHex: "0x7f800000", format: "float" })),
    "Infinity",
  );
  assert.equal(
    formatScalarValue(makeRow({ size: 8, rawHex: "0x400921fb54442d18", format: "float" })),
    "3.141592653589793",
  );

  assert.equal(formatScalarValue(makeRow({ size: 1, rawHex: "0x41", format: "char" })), "'A'");
  assert.equal(formatScalarValue(makeRow({ size: 1, rawHex: "0x00", format: "char" })), "'\\0'");
  assert.equal(formatScalarValue(makeRow({ size: 1, rawHex: "0x0a", format: "char" })), "'\\n'");
  assert.equal(formatScalarValue(makeRow({ size: 1, rawHex: "0x1b", format: "char" })), "'\\x1b'");
  assert.equal(
    formatScalarValue(makeRow({ size: 4, rawHex: "0x00090d42", format: "char" })),
    '"B\\r\\t"',
  );
});

test("formatTooltip and filterWatchRows assemble metadata and ancestor matches", () => {
  const now = Date.now();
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
      lastChangedAtMs: now - 1500,
      changedOnStop: true,
      error: "stale",
    }),
  );
  assert.match(tip, /^motor\.iq/);
  assert.match(tip, /Type: float/);
  assert.match(tip, /Address: 0x20001000\[31:0\]/);
  assert.match(tip, /Prev: 0\.5 \(0x3f000000\) -> Now: 1\.0 \(/);
  assert.match(tip, /Error: stale/);

  const rootA = makeRow({ id: 1, parent: null, name: "motor", expr: "motor" });
  const childA1 = makeRow({ id: 2, parent: 1, name: "iq", expr: "motor.iq", value: "1.2" });
  const childA2 = makeRow({ id: 3, parent: 1, name: "id", expr: "motor.id", value: "0.0" });
  const rootB = makeRow({ id: 4, parent: null, name: "status", expr: "g_status" });
  const rows = [rootA, childA1, childA2, rootB];
  const byId = new Map(rows.map((r) => [r.id, r]));

  assert.equal(filterWatchRows(rows, byId, "   ").length, 4);
  const filtered = filterWatchRows(rows, byId, "iq");
  assert.deepEqual(
    filtered.map((r) => r.id),
    [1, 2, 3],
  );
});
