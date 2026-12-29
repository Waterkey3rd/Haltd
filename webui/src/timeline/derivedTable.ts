/** Pure virtual-scroll windowing math for Derived Tables. */

export const DERIVED_ROW_HEIGHT = 24;
const PAGE = 32;

export function tableWindow(count: number, scrollTop: number) {
  const start = Math.max(0, Math.min(Math.floor(scrollTop / DERIVED_ROW_HEIGHT) - 6, count - PAGE));
  const end = Math.min(count, start + PAGE);
  return {
    start,
    end,
    above: start * DERIVED_ROW_HEIGHT,
    below: (count - end) * DERIVED_ROW_HEIGHT,
  };
}
