import { strict as assert } from "node:assert";
import * as fs from "node:fs";
import * as os from "node:os";
import * as path from "node:path";
import test from "node:test";
import {
  endpointError,
  launchOverrides,
  type ProbeRow,
  planProbeEdit,
  probeChoices,
} from "../probePickerCore";
import { loadWorkspaceHaltdConfig, syncLegacyVscodeToHaltd } from "../projectConfigCore";

const lan = { kind: "xrdap", selector: "mdns:XRobot-XRDAP-ABC" } as const;

test("groups the same board, keeps USB first and never selects an ambiguous address", () => {
  const wifi: ProbeRow = {
    ...lan,
    transport: "tcp",
    serial: "XRobot-XRDAP-ABC",
    product: "XR-DAP",
    address: "192.0.2.1:3241",
  };
  const choices = probeChoices([
    wifi,
    { ...wifi, address: "192.0.2.2:3241", ambiguous: true },
    { ...wifi, selector: "usb:XRobot-XRDAP-ABC", transport: "usb", address: undefined },
    { ...wifi, serial: null, busy: true },
    { ...wifi, serial: null, permissionDenied: true },
  ]);
  assert.equal(choices[0].selection?.kind, "auto");
  assert.equal(choices[1].selection?.selector, "usb:XRobot-XRDAP-ABC");
  assert.deepEqual(choices[2].selection, lan);
  assert.match(choices[3].detail ?? "", /Ambiguous/);
  for (const i of [3, 4, 5]) assert.equal(choices[i].selection, undefined);
  assert.deepEqual(
    probeChoices([]).map((c) => c.action),
    [undefined, "scan", "manual"],
  );
});

test("manual entry requires a valid typed XR-DAP selector", () => {
  for (const value of [
    "tcp:probe.local:3241",
    "tcp:[::1]:3241",
    "mdns:abc",
    "usb:abc",
    "serial:COM7",
  ]) {
    assert.equal(endpointError(value), undefined);
  }
  for (const value of [
    "probe.local",
    "tcp:",
    "tcp:host:0",
    "tcp:host:65536",
    "tcp:host:test",
    "mdns:abc\nprobe:",
    "serial: COM7",
  ]) {
    assert.ok(endpointError(value), value);
  }
});

test("shows effective launch.json selection using DAP field precedence", () => {
  const base = { type: "haltd", probe: { kind: "xrdap", serial: "usb:ABC", selector: "tcp:a" } };
  assert.deepEqual(
    launchOverrides(
      [
        { type: "cppdbg", serial: 42 },
        { type: "haltd", name: "inherits" },
        { ...base, name: "nested" },
        { ...base, name: "legacy", serial: 123, probeKind: "jlink" },
        { ...base, name: "top", serial: 123, probeSelector: "mdns:def" },
        { type: "haltd", name: "partial", probe: "xrdap", dll: "private.dll" },
      ],
      lan,
    ),
    [
      "nested: xrdap · tcp:a",
      "legacy: jlink · 123",
      "top: xrdap · mdns:def",
      "partial: xrdap · mdns:XRobot-XRDAP-ABC (J-Link DLL override)",
    ],
  );
});

test("cancel, stale edit and invalid selection never overwrite the local file", (t) => {
  const root = fs.mkdtempSync(path.join(os.tmpdir(), "haltd-picker-"));
  t.after(() => fs.rmSync(root, { recursive: true, force: true }));
  const pending = planProbeEdit(root, lan);
  assert.deepEqual(fs.readdirSync(root), []);
  fs.mkdirSync(path.dirname(pending.file));
  const changed = "probe: {kind: jlink, selector: 123}\n";
  fs.writeFileSync(pending.file, changed);
  assert.throws(() => pending.save(), /changed/);
  assert.throws(() => planProbeEdit(root, { ...lan, selector: "tcp:host\nother: x" }));
  assert.equal(fs.readFileSync(pending.file, "utf8"), changed);
});

test("after restart the local endpoint wins, then Auto clears inherited legacy fields", (t) => {
  const root = fs.mkdtempSync(path.join(os.tmpdir(), "haltd-picker-"));
  t.after(() => fs.rmSync(root, { recursive: true, force: true }));
  const dir = path.join(root, ".haltd");
  fs.mkdirSync(dir);
  const project = path.join(dir, "project.yaml");
  const shared =
    'probe: {kind: jlink, selector: 777, dll: "shared.so"}\ntarget: {device: STM32F407VG}\n';
  fs.writeFileSync(project, shared);
  const file = path.join(dir, "local.yaml");
  const legacy = "# Leave this alone\ntarget: {serial: 42, dll: legacy.so, speed: 4000}\n";
  for (const probe of [
    "probe: {kind: jlink, serial: 123, logFile: debug.log} # flow\n",
    "probe:\n  kind: jlink\n  serial: 123 # serial\n  logFile: debug.log\n",
  ]) {
    fs.writeFileSync(file, legacy + probe);
    const selection = planProbeEdit(root, lan);
    assert.equal(selection.clearDll, true);
    selection.save();
    const persisted = fs.readFileSync(file, "utf8");
    assert.ok(persisted.startsWith(legacy));
    assert.ok(persisted.includes("logFile: debug.log"));
    assert.ok(!persisted.includes("selector:"));
    const loaded = loadWorkspaceHaltdConfig(root);
    assert.equal(loaded.probeKind, lan.kind);
    assert.equal(loaded.probeSelector, lan.selector);
    assert.equal(loaded.dll, undefined);
    planProbeEdit(root, { kind: "auto", selector: "" }).save();
    const auto = loadWorkspaceHaltdConfig(root);
    assert.equal(auto.probeKind, "auto");
    assert.equal(auto.probeSelector, undefined);
    assert.equal(auto.serial, undefined);
    assert.equal(auto.dll, undefined);
    assert.equal(auto.speed, 4000);
    assert.equal(fs.readFileSync(project, "utf8"), shared);
  }
});

test("launch migration cannot re-insert a legacy selector after an explicit Auto choice", (t) => {
  const root = fs.mkdtempSync(path.join(os.tmpdir(), "haltd-picker-"));
  t.after(() => fs.rmSync(root, { recursive: true, force: true }));
  fs.mkdirSync(path.join(root, ".vscode"));
  fs.writeFileSync(
    path.join(root, ".vscode", "launch.json"),
    JSON.stringify({
      configurations: [
        { type: "haltd", request: "launch", device: "STM32F407VG", serial: 456, dll: "path.so" },
      ],
    }),
  );
  syncLegacyVscodeToHaltd(root);
  const plan = planProbeEdit(root, { kind: "auto", selector: "" });
  plan.save();
  syncLegacyVscodeToHaltd(root);
  assert.equal(loadWorkspaceHaltdConfig(root).serial, undefined);
  assert.equal(loadWorkspaceHaltdConfig(root).dll, undefined);
});

test("unsupported or conflicting YAML is never rewritten", (t) => {
  const root = fs.mkdtempSync(path.join(os.tmpdir(), "haltd-picker-"));
  t.after(() => fs.rmSync(root, { recursive: true, force: true }));
  const file = planProbeEdit(root, lan).file;
  fs.mkdirSync(path.dirname(file));
  for (const text of [
    "probe: {kind: auto,\n selector: abc}\n",
    "probe: {serial: ABC, selector: DEF}\n",
    "probe: *defaults\n",
    "probe:\n  kind: auto\nprobe: {kind: jlink}\n",
  ]) {
    fs.writeFileSync(file, text);
    assert.throws(() => planProbeEdit(root, lan));
    assert.equal(fs.readFileSync(file, "utf8"), text);
  }
});
