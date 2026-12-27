import { strict as assert } from "node:assert";
import test from "node:test";
import {
  formatLaunchOutcomeError,
  PREVIEW_HTTP_PORT,
  resolveAdapterExecutable,
  resolveChannelConfig,
  STABLE_HTTP_PORT,
} from "../channelConfig";

test("stable and preview channel configs share zero ports, dirs, or extension IDs", () => {
  const stable = resolveChannelConfig({
    name: "haltd-embedded",
    publisher: "WaterKeyqwq",
  });
  const preview = resolveChannelConfig({
    name: "haltd-preview",
    publisher: "WaterKeyqwq",
    haltdChannel: "preview",
    haltdHttpPort: PREVIEW_HTTP_PORT,
    haltdDapPort: PREVIEW_HTTP_PORT + 1,
  });

  assert.equal(stable.channel, "stable");
  assert.equal(stable.httpPort, STABLE_HTTP_PORT);
  assert.equal(stable.dapPort, STABLE_HTTP_PORT + 1);
  assert.equal(stable.projectWriteDir, ".haltd");
  assert.deepEqual(stable.serveEnsureArgs, ["serve", "--ensure"]);
  assert.deepEqual(stable.dapArgs, ["dap"]);

  assert.equal(preview.channel, "preview");
  assert.equal(preview.httpPort, PREVIEW_HTTP_PORT);
  assert.equal(preview.dapPort, PREVIEW_HTTP_PORT + 1);
  assert.equal(preview.projectWriteDir, ".haltd-preview");
  assert.notEqual(stable.extensionId, preview.extensionId);
  assert.notEqual(stable.httpPort, preview.httpPort);
  assert.notEqual(stable.dapPort, preview.dapPort);
  assert.notEqual(stable.projectWriteDir, preview.projectWriteDir);
  assert.ok(preview.serveEnsureArgs.includes("--preview"));
  assert.ok(preview.dapArgs.includes("--preview"));
});

test("resolveAdapterExecutable preserves explicit haltd.path and prioritizes bundled binary on Linux/Windows", () => {
  assert.equal(
    resolveAdapterExecutable(
      "linux",
      "/custom/haltd-old",
      "/ext",
      "/home/dev",
      (p) => p === "/ext/bin/haltd",
    ),
    "/custom/haltd-old",
  );
  assert.equal(
    resolveAdapterExecutable("linux", "haltd", "/ext", "/home/dev", (p) => p === "/ext/bin/haltd"),
    "/ext/bin/haltd",
  );
  assert.equal(
    resolveAdapterExecutable(
      "win32",
      "haltd.exe",
      "C:\\ext",
      "C:\\Users\\dev",
      (p) => p === "C:\\ext\\bin\\haltd.exe",
    ),
    "C:\\ext\\bin\\haltd.exe",
  );
  assert.equal(
    resolveAdapterExecutable(
      "win32",
      undefined,
      "C:\\ext",
      "C:\\Users\\dev",
      (p) => p === "C:\\Users\\dev\\.cargo\\bin\\haltd.exe",
    ),
    "C:\\Users\\dev\\.cargo\\bin\\haltd.exe",
  );
});

test("formatLaunchOutcomeError turns structured LaunchOutcome JSON into actionable messages", () => {
  const busy = formatLaunchOutcomeError(
    JSON.stringify({ kind: "busyConflict", reasons: ["recording", "flashing"] }),
    "fallback",
  );
  assert.match(busy, /recording, flashing/);
  assert.match(busy, /refusing to terminate/i);

  const incompat = formatLaunchOutcomeError(
    JSON.stringify({
      kind: "versionIncompatible",
      expectedVersion: "0.10.1",
      identity: { version: "0.9.3" },
    }),
    "fallback",
  );
  assert.match(incompat, /0\.9\.3/);
  assert.match(incompat, /0\.10\.1/);

  const wrong = formatLaunchOutcomeError(
    JSON.stringify({ kind: "wrongService", httpPort: 47210, detail: "HTTP 404" }),
    "fallback",
  );
  assert.match(wrong, /47210/);
  assert.match(wrong, /HTTP 404/);
});
