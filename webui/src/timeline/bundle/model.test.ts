import { expect, it, vi } from "vitest";
import {
  buildCompatCliCommand,
  defaultBundleOutputDir,
  exportRedactedBundle,
  formatMissingResource,
  inspectArtifactCompat,
  parseTokens,
  previewBundleRedaction,
} from "./model";

it("formats shell-safe compat inspect CLI commands and default bundle paths", () => {
  expect(defaultBundleOutputDir("/tmp/runs/run_1/")).toBe("/tmp/runs/run_1_bundle_v1");
  expect(buildCompatCliCommand("/tmp/my'run/bundle")).toBe(
    "haltd compat inspect '/tmp/my'\\''run/bundle'",
  );
  expect(parseTokens("SN-1, host-a\nSN-2 , ")).toEqual(["SN-1", "host-a", "SN-2"]);
  expect(formatMissingResource({ kind: "missingElf" }, true)).toContain("MissingElf");
  expect(formatMissingResource({ kind: "missingIndex" }, false)).toContain("MissingIndex");
});

it("runs two-step previewOnly redaction before exporting and inspecting Bundle v1", async () => {
  const call = vi
    .fn()
    .mockResolvedValueOnce({
      entries: [
        {
          field: "faultCards[0].file",
          originalPreview: "/home/dev/app.c",
          redactedValue: "<redacted-path>/app.c",
          reason: "stripAbsolutePaths",
        },
      ],
    })
    .mockResolvedValueOnce({
      bundleFormatVersion: 1,
      producerVersion: "0.10.1",
      executesCode: false,
      missingResources: [{ kind: "missingElf" }],
      redaction: { entries: [] },
      files: [{ relativePath: "run/seg_000001.hlrec3", bytes: 512, blake3Hex: "abc" }],
    })
    .mockResolvedValueOnce({
      manifest: null,
      batchesCount: null,
      boundariesCount: null,
      rttChunksCount: null,
      compat: {
        productVersion: "0.10.1",
        readerFormatVersion: 3,
        artifactKind: "bundle",
        detectedFormatVersion: 3,
        readability: {
          class: "partiallyReadable",
          reasons: ["missingElf"],
          missingResources: [{ kind: "missingElf" }],
          droppedTailBytes: 0,
        },
        totalSamples: 100,
        segmentCount: 1,
        missingResources: [{ kind: "missingElf" }],
        inputUntouched: true,
        exitCodeHint: 0,
      },
    });

  const preview = await previewBundleRedaction(
    { call },
    {
      sourceRunDir: "/tmp/run_1",
      elfAvailable: false,
      stripAbsolutePaths: true,
      redactTokens: ["SN-602710142"],
    },
  );
  expect(preview.entries).toHaveLength(1);
  const manifest = await exportRedactedBundle(
    { call },
    {
      sourceRunDir: "/tmp/run_1",
      outputDir: "/tmp/bundle_1",
      elfAvailable: false,
      stripAbsolutePaths: true,
      redactTokens: ["SN-602710142"],
    },
  );
  expect(manifest.executesCode).toBe(false);
  const inspected = await inspectArtifactCompat({ call }, "/tmp/bundle_1");
  expect(inspected.compat.readability.class).toBe("partiallyReadable");
  expect(inspected.compat.inputUntouched).toBe(true);
  expect(call.mock.calls.map(([m, p]) => [m, (p as Record<string, unknown>).previewOnly])).toEqual([
    ["preview.bundle.export", true],
    ["preview.bundle.export", false],
    ["preview.bundle.inspect", undefined],
  ]);
});
