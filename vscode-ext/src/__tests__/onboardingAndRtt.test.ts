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
    { index: 3, name: "  ", direction: "up", size: 8, decoder: "struct" },
    { index: 0, name: " Terminal ", direction: "up", size: 1024, decoder: "text" },
    { index: 0, name: "Terminal", direction: "down", size: 64, decoder: "none" },
    { index: 1, name: "unused", direction: "up", size: 0, decoder: "text" },
    { index: 2, name: "log", direction: "up", size: 2048, decoder: "key-value" },
  ]);
  assert.deepEqual(result, [
    { index: 3, name: "", decoder: "struct", size: 8 },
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

function collectTsFiles(dir: string): string[] {
  const out: string[] = [];
  for (const entry of fs.readdirSync(dir, { withFileTypes: true })) {
    if (entry.name === "__tests__") continue;
    const full = path.join(dir, entry.name);
    if (entry.isDirectory()) out.push(...collectTsFiles(full));
    else if (entry.name.endsWith(".ts")) out.push(full);
  }
  return out;
}

function resolveNlsValue(raw: string, dict: Record<string, string>): string {
  const match = /^%([a-zA-Z0-9._-]+)%$/.exec(raw);
  return match ? (dict[match[1]] ?? "") : raw;
}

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
  const steps = pkg.contributes?.walkthroughs?.[0]?.steps ?? [];
  assert.ok(steps.length >= 4);
  for (const step of steps) {
    const rawMd = step.media?.markdown;
    assert.ok(rawMd, "every walkthrough step should provide markdown media");
    const enMd = resolveNlsValue(rawMd, en);
    const zhMd = resolveNlsValue(rawMd, zh);
    assert.ok(fs.existsSync(path.join(root, enMd)), `missing EN walkthrough media: ${enMd}`);
    assert.ok(fs.existsSync(path.join(root, zhMd)), `missing zh-CN walkthrough media: ${zhMd}`);
  }

  const bundlePath = path.join(root, "l10n", "bundle.l10n.zh-cn.json");
  const bundle = JSON.parse(fs.readFileSync(bundlePath, "utf8")) as Record<string, string>;
  const l10nRe = /vscode\.l10n\.t\(\s*(?:"((?:[^"\\]|\\.)*)"|'((?:[^'\\]|\\.)*)')/g;
  const codeKeys = new Set<string>();
  for (const file of collectTsFiles(path.join(root, "src"))) {
    const text = fs.readFileSync(file, "utf8");
    for (const match of text.matchAll(l10nRe)) {
      const raw = match[1] ?? match[2] ?? "";
      const decoded = raw.replace(/\\"/g, '"').replace(/\\'/g, "'").replace(/\\n/g, "\n");
      codeKeys.add(decoded);
    }
  }
  assert.deepEqual(
    Object.keys(bundle).sort(),
    [...codeKeys].sort(),
    "l10n/bundle.l10n.zh-cn.json must match all vscode.l10n.t() literals in src/",
  );
  for (const [k, v] of Object.entries(bundle)) {
    assert.ok(v.trim().length > 0, `empty zh-CN translation for "${k}"`);
  }
});
