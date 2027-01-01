import { describe, expect, it } from "vitest";
import { isMinimalChrome, nextSplitSurface, resolveInitialSurface, surfaceToPath } from "./surface";

describe("Single-Page Workbench surface routing", () => {
  it("resolves query ?surface= ahead of body attribute and pathname", () => {
    expect(resolveInitialSurface("/timeline", "?surface=console", "info")).toBe("console");
    expect(resolveInitialSurface("/timeline", "?surface=rtt")).toBe("console");
    expect(resolveInitialSurface("/", "?surface=watch")).toBe("watch");
    expect(resolveInitialSurface("/", "", "info")).toBe("info");
    expect(resolveInitialSurface("/rtt", "")).toBe("console");
    expect(resolveInitialSurface("/watch", "")).toBe("watch");
    expect(resolveInitialSurface("/info", "")).toBe("info");
    expect(resolveInitialSurface("/", "")).toBe("timeline");
  });

  it("maps surfaces back to canonical paths and cycles split modes", () => {
    expect(surfaceToPath("timeline")).toBe("/timeline");
    expect(surfaceToPath("console")).toBe("/rtt");
    expect(surfaceToPath("watch")).toBe("/watch");
    expect(surfaceToPath("info")).toBe("/info");

    expect(nextSplitSurface(null)).toBe("console");
    expect(nextSplitSurface("console")).toBe("watch");
    expect(nextSplitSurface("watch")).toBeNull();
    expect(nextSplitSurface("watch", ["console", "watch", "custom"])).toBe("custom");
    expect(nextSplitSurface("custom", ["console", "watch", "custom"])).toBeNull();
    expect(isMinimalChrome("?surface=watch&chrome=minimal")).toBe(true);
    expect(isMinimalChrome("?surface=watch")).toBe(false);
  });
});
