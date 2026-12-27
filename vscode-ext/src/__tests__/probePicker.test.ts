import { strict as assert } from "node:assert";
import test from "node:test";
import { endpointError, launchOverrides, type ProbeRow, probeChoices } from "../probePickerCore";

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
