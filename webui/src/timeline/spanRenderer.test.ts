import { expect, it } from "vitest";
import { spanAt } from "./spanRenderer";

it("resolves painted annotation order and leaves the waveform free for panning", () => {
  const base = {
    id: "a",
    label: "a",
    detail: "",
    severity: "info" as const,
    startSec: 0,
    endSec: 4,
  };
  const marker = { ...base, id: "b", startSec: 2, endSec: 2 };
  const hit = (x: number, y: number) => spanAt([base, marker], x, y, 100, (t) => t * 10);
  expect(hit(22, 5)).toBe(marker);
  expect(hit(24, 5)).toBe(base);
  expect(hit(24, 45)).toBeUndefined();
  expect(hit(60, 5)).toBeUndefined();
});
