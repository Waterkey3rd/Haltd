import { strict as assert } from "node:assert";
import * as fs from "node:fs";
import * as path from "node:path";
import test from "node:test";
import { activeUpChannels, applyLocalEchoInput, terminalTitle } from "../rttTerminalCore";

function extensionRoot(): string {
  const found = [path.resolve(__dirname, ".."), path.resolve(__dirname, "../..")].find((dir) =>
    fs.existsSync(path.join(dir, "package.json")),
  );
  assert.ok(found, "expected vscode-ext root containing package.json");
  return found;
}

test("activeUpChannels filters zero-size and down channels", () => {
  const result = activeUpChannels([
    { index: 0, name: " Terminal ", direction: "up", size: 1024, decoder: "text" },
    { index: 0, name: "Terminal", direction: "down", size: 64, decoder: "none" },
    { index: 1, name: "unused", direction: "up", size: 0, decoder: "text" },
    { index: 2, name: "log", direction: "up", size: 2048, decoder: "key-value" },
  ]);
  assert.deepEqual(result, [
    { index: 0, name: "Terminal", decoder: "text", size: 1024 },
    { index: 2, name: "log", decoder: "key-value", size: 2048 },
  ]);
  assert.equal(terminalTitle(0, ""), "RTT");
  assert.equal(terminalTitle(0, "Terminal"), "RTT #0 Terminal");
  assert.equal(terminalTitle(2, ""), "RTT #2");
});

test("applyLocalEchoInput buffers lines, supports backspace and Ctrl+C", () => {
  let buf = "";
  let step = applyLocalEchoInput(buf, "helx");
  assert.equal(step.nextBuffer, "helx");
  assert.equal(step.echo, "helx");
  assert.equal(step.send, undefined);
  buf = step.nextBuffer;

  step = applyLocalEchoInput(buf, "\x7flo\r");
  assert.equal(step.nextBuffer, "");
  assert.equal(step.echo, "\b \blo\r\n");
  assert.equal(step.send, "hello\n");
  buf = step.nextBuffer;

  step = applyLocalEchoInput("abc", "\x03");
  assert.equal(step.nextBuffer, "");
  assert.equal(step.echo, "^C\r\n");
  assert.equal(step.send, "\x03");
});

test("package.json %key% placeholders, nls bundles, and walkthrough media are complete", () => {
  const root = extensionRoot();
  const pkgRaw = fs.readFileSync(path.join(root, "package.json"), "utf8");
  const en = JSON.parse(fs.readFileSync(path.join(root, "package.nls.json"), "utf8")) as Record<
    string,
    string
  >;
  const zh = JSON.parse(
    fs.readFileSync(path.join(root, "package.nls.zh-cn.json"), "utf8"),
  ) as Record<string, string>;

  assert.deepEqual(
    Object.keys(zh).sort(),
    Object.keys(en).sort(),
    "package.nls.zh-cn.json must match package.nls.json keys exactly",
  );

  const usedKeys = new Set<string>();
  for (const match of pkgRaw.matchAll(/"%([a-zA-Z0-9._-]+)%"/g)) {
    usedKeys.add(match[1]);
  }
  assert.ok(usedKeys.size > 20, "expected package.json to reference l10n keys");
  for (const key of usedKeys) {
    assert.ok(key in en, `missing key in package.nls.json: ${key}`);
    assert.ok(key in zh, `missing key in package.nls.zh-cn.json: ${key}`);
  }

  const pkg = JSON.parse(pkgRaw) as {
    l10n?: string;
    contributes?: {
      walkthroughs?: Array<{
        steps?: Array<{ media?: { markdown?: string } }>;
      }>;
    };
  };
  assert.equal(pkg.l10n, "./l10n");
  assert.ok(fs.existsSync(path.join(root, "l10n", "bundle.l10n.zh-cn.json")));
  const steps = pkg.contributes?.walkthroughs?.[0]?.steps ?? [];
  assert.ok(steps.length >= 4);
  for (const step of steps) {
    const md = step.media?.markdown;
    assert.ok(md, "every walkthrough step should provide markdown media");
    assert.ok(fs.existsSync(path.join(root, md)), `missing walkthrough media: ${md}`);
  }
});
