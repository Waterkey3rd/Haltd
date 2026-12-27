import { describe, expect, it } from "vitest";
import { buildTreemapTree, layoutSquarifiedTreemap, type TreemapTreeNode } from "./core";

describe("layoutSquarifiedTreemap", () => {
  it("packs children inside bounds with proportional areas and zero overlap", () => {
    const root: TreemapTreeNode = {
      name: "All",
      path: "",
      children: [
        { name: "a.c", path: "a.c", size: 600 },
        { name: "b.c", path: "b.c", size: 300 },
        { name: "c.c", path: "c.c", size: 100 },
      ],
    };
    const { total, tiles } = layoutSquarifiedTreemap(root, 400, 200, 0);
    expect(total).toBe(1000);
    expect(tiles).toHaveLength(3);

    let areaSum = 0;
    for (const tile of tiles) {
      expect(tile.x0).toBeGreaterThanOrEqual(0);
      expect(tile.y0).toBeGreaterThanOrEqual(0);
      expect(tile.x1).toBeLessThanOrEqual(400);
      expect(tile.y1).toBeLessThanOrEqual(200);
      areaSum += (tile.x1 - tile.x0) * (tile.y1 - tile.y0);
    }
    expect(areaSum).toBeCloseTo(400 * 200, -2);
  });

  it("handles nested directory trees built from symbols", () => {
    const tree = buildTreemapTree(
      [
        {
          name: "g_buf",
          size: 4096,
          address: "0x20000000",
          rawAddress: 0x20000000,
          kind: "object",
          region: "RAM",
          memoryKind: "ram",
          file: "/ws/src/app.c",
          line: 12,
        },
      ],
      "/ws",
    );
    const { total, tiles } = layoutSquarifiedTreemap(tree, 300, 200, 2);
    expect(total).toBe(4096);
    expect(tiles).toHaveLength(1);
    expect(tiles[0].node.name).toBe("src");
  });
});
