import assert from "node:assert/strict";
import { spawn } from "node:child_process";
import { mkdtempSync, rmSync, writeFileSync } from "node:fs";
import { createServer } from "node:http";
import { tmpdir } from "node:os";
import { join } from "node:path";
import test from "node:test";
import { fileURLToPath } from "node:url";
import manifest from "./plugin.json" with { type: "json" };

test("Winc sends only the selected or extracted expression from the unsaved buffer", async (t) => {
  const cacheRoot = mkdtempSync(join(tmpdir(), "winc-add-"));
  const actions = [];
  const server = createServer(async (req, res) => {
    let body = "";
    for await (const part of req) body += part;
    const { method, params } = JSON.parse(body);
    if (method === "workbench.add") actions.push(params);
    res.end(JSON.stringify({ result: method === "paths.info" ? { cacheRoot } : { queued: true } }));
  });
  t.after(() => {
    server.close();
    rmSync(cacheRoot, { recursive: true, force: true });
  });
  await new Promise((resolve) => server.listen(0, "127.0.0.1", resolve));
  const port = server.address().port;
  const file = join(cacheRoot, `workbench-${port}.json`);
  const ticket = "b".repeat(64);
  writeFileSync(file, JSON.stringify({ ticket, workspace: cacheRoot }));
  function run(view, range) {
    const cmd = manifest.contributes.commands.find((c) => c.id === `add-${view}`);
    const args = cmd.args.map((arg) =>
      arg
        .replace("${plugin:dir}", fileURLToPath(new URL(".", import.meta.url)))
        .replace(/\$\{selection:\w+\}/, () => range.shift()),
    );
    const child = spawn(cmd.command, args, {
      cwd: cacheRoot,
      env: { ...process.env, HALTD_PORT: String(port) },
    });
    child.stdin.end("private comment\r\n/*😀*/ motor->speed + adc[0];");
    return new Promise((resolve) => child.on("close", resolve));
  }
  assert.equal(await run("watch", [2, 16, 2, 16]), 0);
  assert.equal(await run("timeline", [2, 22, 2, 28]), 0);
  assert.equal(await run("watch", [2, 20, 2, 20]), 1);
  writeFileSync(file, JSON.stringify({ ticket, workspace: tmpdir() }));
  assert.equal(await run("watch", [2, 16, 2, 16]), 1);
  assert.deepEqual(actions, [
    { view: "watch", expr: "motor->speed", ticket },
    { view: "timeline", expr: "adc[0]", ticket },
  ]);
});
