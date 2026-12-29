import { strict as assert } from "node:assert";
import * as path from "node:path";
import test from "node:test";
import { extractElfFromLaunchJson } from "../offlineSymbolsCore";

test("extracts and expands haltd elf path from launch.json with JSONC comments", () => {
  const root = path.resolve("/tmp/ws-demo");
  const launchJson = `{
    // User comment about debug targets
    "version": "0.2.0",
    "configurations": [
      {
        "name": "Other",
        "type": "cortex-debug",
        "elf": "\${workspaceFolder}/build/other.elf"
      },
      {
        /* Primary haltd launch config */
        "name": "Haltd Debug",
        "type": "haltd",
        "request": "launch",
        "elf": "\${workspaceFolder}/build/Debug/screen.elf",
      },
    ],
  }`;
  assert.equal(
    extractElfFromLaunchJson(launchJson, root),
    path.join(root, "build/Debug/screen.elf"),
  );
});

test("resolves relative elf path against workspaceRoot and ignores missing or malformed JSON", () => {
  const root = path.resolve("/tmp/ws-rel");
  const relLaunch = JSON.stringify({
    configurations: [{ type: "haltd", request: "attach", elf: "out/firmware.elf" }],
  });
  assert.equal(extractElfFromLaunchJson(relLaunch, root), path.resolve(root, "out/firmware.elf"));

  assert.equal(
    extractElfFromLaunchJson('{ "configurations": [ { "type": "haltd" } ] }', root),
    undefined,
  );
  assert.equal(extractElfFromLaunchJson("{ not valid json", root), undefined);
});

test("offline ELF paths use the project resolver after selecting a nonempty entry", () => {
  const root = path.resolve("ws with spaces");
  const launch = JSON.stringify({
    configurations: [
      { type: "haltd", elf: " " },
      { type: "haltd", elf: "  ${workspaceFolder}/out/../app.elf  " },
    ],
  });
  assert.equal(extractElfFromLaunchJson(launch, root), path.join(root, "app.elf"));
});
