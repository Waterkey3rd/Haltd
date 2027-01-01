import { strict as assert } from "node:assert";
import test from "node:test";
import {
  DEFAULT_HTTP_PORT,
  ensuredBuildId,
  formatLaunchOutcomeError,
  resolveAdapterExecutable,
  resolveChannelConfig,
} from "../channelConfig";

test("development and packaged extensions both use unified v2 channel and .haltd", () => {
  for (const config of [resolveChannelConfig(), resolveChannelConfig({ name: "haltd-embedded" })]) {
    assert.equal(config.channel, "v2");
    assert.equal(config.extensionId, "WaterKeyqwq.haltd-embedded");
    assert.equal(config.httpPort, DEFAULT_HTTP_PORT);
    assert.equal(config.projectWriteDir, ".haltd");
    assert.deepEqual(config.dapArgs, ["--port", "47210", "dap", "--dap-port", "47211"]);
    assert.deepEqual(config.serveEnsureArgs, [
      "--port",
      "47210",
      "serve",
      "--dap-port",
      "47211",
      "--ensure",
      "--json",
    ]);
  }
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
      expectedProtocol: 2,
      expectedBuildId: "0.10.1+deadbeef",
      identity: { version: "0.9.3", protocolVersion: 1, buildId: "haltd-0.9.3", pid: 4242 },
    }),
    "fallback",
  );
  assert.match(incompat, /0\.9\.3/);
  assert.match(incompat, /0\.10\.1/);
  assert.match(incompat, /0\.10\.1\+deadbeef/);
  assert.match(incompat, /PID 4242/);

  // Multi-line stdout (e.g. LaunchOutcome followed by a secondary JSON envelope)
  const multiLine = `${JSON.stringify({
    kind: "busyConflict",
    reasons: ["debugging"],
    identity: { pid: 9911 },
  })}\n${JSON.stringify({ ok: false, error: { code: "E_TARGET" } })}`;
  const busyMulti = formatLaunchOutcomeError(multiLine, "fallback");
  assert.match(busyMulti, /PID 9911/);
  assert.match(busyMulti, /debugging/);

  const wrong = formatLaunchOutcomeError(
    JSON.stringify({ kind: "wrongService", httpPort: 47210, detail: "HTTP 404" }),
    "fallback",
  );
  assert.match(wrong, /47210/);
  assert.match(wrong, /HTTP 404/);
});

test("Linux fallback uses the selected CLI build even when the VSIX only bundles haltd.exe", () => {
  const config = resolveChannelConfig({ haltdBuildId: "0.10.2+f0988829" });
  assert.equal(
    resolveAdapterExecutable(
      "linux",
      "haltd",
      "/ext",
      undefined,
      (p) => p === "/ext/bin/haltd.exe",
    ),
    "haltd",
  );
  assert.equal("expectedBuildId" in config, false);
  for (const kind of ["started", "reused"]) {
    const stdout = JSON.stringify({ kind, identity: { buildId: "0.10.2+0fde8f41" } });
    assert.equal(ensuredBuildId(stdout), "0.10.2+0fde8f41");
  }
  assert.throws(() => ensuredBuildId("{}"), /Missing daemon build/);
});
