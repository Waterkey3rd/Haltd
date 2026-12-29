import { describe, expect, it } from "vitest";
import { filterPaletteItems, matchPaletteScore, type PaletteItem } from "./commandPalette";

const ITEMS: PaletteItem[] = [
  {
    id: "1",
    group: "Actions",
    label: "Offline analysis",
    keywords: "decode operator",
    run: () => {},
  },
  { id: "2", group: "Actions", label: "Export CSV", keywords: "save file", run: () => {} },
  { id: "3", group: "Signals", label: "motor.iq", detail: "float", run: () => {} },
  { id: "4", group: "Runs", label: "run_03af7ecd", keywords: "replay history", run: () => {} },
];

describe("commandPalette ranking & filtering", () => {
  it("matches multi-token queries across label, detail, and keywords", () => {
    expect(filterPaletteItems(ITEMS, "motor float").map((x) => x.id)).toEqual(["3"]);
    expect(filterPaletteItems(ITEMS, "replay").map((x) => x.id)).toEqual(["4"]);
    expect(filterPaletteItems(ITEMS, "nonexistent")).toEqual([]);
  });

  it("ranks prefix matches ahead of mid-string matches", () => {
    const prefix = matchPaletteScore({ label: "Export CSV" }, "export");
    const mid = matchPaletteScore({ label: "Quick export" }, "export");
    expect(prefix).toBeGreaterThan(mid);
  });
});
