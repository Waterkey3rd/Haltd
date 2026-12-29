import { describe, expect, it } from "vitest";
import { forgetDescendants, reorderWatchRoots, visitWatchTree } from "./watchTree";

describe("Live Watch tree shared by both hosts", () => {
  const nodes = new Map([0, 1, 2, 3, -1].map((id) => [id, { id, expanded: id !== 1 }]));
  const children = new Map([
    [0, [1, 99, 3]],
    [1, [2]],
  ]);

  it("projects visible rows in root and sibling order, skipping missing nodes", () => {
    const ids: number[] = [];
    visitWatchTree([-1, 0], nodes, children, "visible", (node) => ids.push(node.id));
    expect(ids).toEqual([-1, 0, 1, 3]);
  });

  it("propagates rate updates into collapsed branches but not sibling roots", () => {
    const ids: number[] = [];
    visitWatchTree([0], nodes, children, "all", (node) => ids.push(node.id));
    expect(ids).toEqual([0, 1, 2, 3]);
  });

  it("cleans metadata bottom up without deleting the parent or unrelated branches", () => {
    const links = new Map(children).set(-1, [-2]);
    const removed: number[] = [];
    forgetDescendants(0, links, (id) => removed.push(id));
    expect(removed).toEqual([2, 1, 99, 3]);
    expect([...links]).toEqual([[-1, [-2]]]);
  });

  it("accepts only current roots once and preserves roots missing from a stale drag", () => {
    expect(reorderWatchRoots([0, 4, -1, 5], [-1, 1, 4, -1, 99])).toEqual([-1, 4, 0, 5]);
  });
});
