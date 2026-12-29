import { expect, it } from "vitest";
import { tableKey } from "./derivedDrawer";
import { tableWindow } from "./derivedTable";

it("exposes every row of long tables without changing the scroll extent", () => {
  for (const count of [0, 3, 80, 16384]) {
    for (let i = 0; i < count; i += 7) {
      const { start, end, above, below } = tableWindow(count, i * 24);
      expect(start <= i && i < end).toBe(true);
      expect(end - start).toBeLessThanOrEqual(32);
      expect(above + (end - start) * 24 + below).toBe(count * 24);
    }
    expect(tableWindow(count, count * 24).end).toBe(count);
  }
});

it("keys derived tables stably across changes in other mounted operators", () => {
  expect(tableKey("live", "opA:frames")).toBe(tableKey("live", "opA:frames"));
  expect(tableKey("live", "opA:frames")).not.toBe(tableKey("offline", "opA:frames"));
});
