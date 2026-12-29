import { expect, it } from "vitest";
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
