import { expect, it, vi } from "vitest";
import { readHistory } from "./previewHistory";

it("closes only its own isolated view even on a failed snapshot", async () => {
  const call = vi
    .fn()
    .mockResolvedValueOnce({ runId: "a", totalSamples: 10 })
    .mockResolvedValueOnce({ viewId: 22 })
    .mockRejectedValueOnce(new Error("read failed"))
    .mockResolvedValueOnce({});
  await expect(readHistory({ call }, "dir")).rejects.toThrow("read failed");
  expect(call.mock.calls).toEqual([
    ["preview.run.summary", { dir: "dir" }],
    ["preview.view.open", { dir: "dir" }],
    ["preview.view.snapshot", { viewId: 22 }],
    ["preview.view.close", { viewId: 22 }],
  ]);
});
it("does not materialize long Runs in a browser", async () => {
  const summary = { totalSamples: 18000000 };
  const call = vi.fn().mockResolvedValue(summary);
  expect(await readHistory({ call }, "large")).toEqual({ summary });
  expect(call).toHaveBeenCalledTimes(1);
});
