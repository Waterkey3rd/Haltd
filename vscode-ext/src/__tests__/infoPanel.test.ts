import { strict as assert } from "node:assert";
import test from "node:test";
import {
  buildBaselineFromMap,
  buildTreemapTree,
  computeFileDeltas,
  formatBytes,
  formatDeltaBytes,
  groupFreezePeripherals,
  matchSelectedProbeId,
  quickFreezePresets,
  regionDelta,
} from "../infoPanelCore";
import { upsertHaltdLocalYaml, upsertHaltdProjectYaml } from "../projectConfigCore";

test("upsertHaltdProjectYaml updates debug flags and freezeOnHalt while preserving comments", () => {
  const existing = [
    "# Team shared config",
    "target:",
    '  device: "STM32H723VG"',
    '  elf: "build/app.elf"',
    "",
    "debug:",
    "  # keep this safety note",
    "  maskInterruptsOnStep: true",
    "  vectorCatch: true",
    "  freezeOnHalt: [iwdg1]",
    "",
  ].join("\n");

  const next = upsertHaltdProjectYaml(existing, {
    maskInterruptsOnStep: false,
    freezeOnHalt: ["tim1", "tim8", "iwdg1", "tim1"],
  });

  assert.equal(next.changed, true);
  assert.ok(next.text.includes("# keep this safety note"));
  assert.ok(next.text.includes("maskInterruptsOnStep: false"));
  assert.ok(next.text.includes("freezeOnHalt: [tim1, tim8, iwdg1]"));
  assert.ok(next.text.includes('device: "STM32H723VG"'));
});

test("upsertHaltdProjectYaml cleanly replaces multiline YAML lists without leaving orphan items", () => {
  const existing = [
    "target:",
    '  device: "STM32H723VG"',
    "  speed: 4000",
    "debug:",
    "  freezeOnHalt:",
    "    - tim1",
    "    - iwdg1",
    "  vectorCatch: true",
    "",
  ].join("\n");

  const next = upsertHaltdProjectYaml(existing, {
    freezeOnHalt: ["tim1", "tim8"],
    vectorCatch: false,
  });

  assert.equal(next.changed, true);
  assert.ok(next.text.includes("  freezeOnHalt: [tim1, tim8]\n"));
  assert.ok(!next.text.includes("- tim1"));
  assert.ok(!next.text.includes("- iwdg1"));
  assert.ok(next.text.includes("  vectorCatch: false\n"));
});

test("upsertHaltdLocalYaml updates speed, flash, elf, and runToMain overrides cleanly", () => {
  const existing = "target:\n  speed: 4000\n  flash: changed\n";
  const next = upsertHaltdLocalYaml(existing, {
    speed: "auto",
    flash: "always",
    runToMain: false,
  });
  assert.equal(next.changed, true);
  assert.ok(next.text.includes('  speed: "auto"'));
  assert.ok(next.text.includes("  flash: always"));
  assert.ok(next.text.includes("  runToMain: false"));
});

test("groupFreezePeripherals categorizes and sorts watchdogs, timers, and comms", () => {
  const peripherals = [
    { name: "i2c1", addr: 0x5c00103c, bit: 21 },
    { name: "tim15", addr: 0x5c00104c, bit: 16 },
    { name: "tim2", addr: 0x5c00103c, bit: 0 },
    { name: "iwdg1", addr: 0x5c001054, bit: 18 },
    { name: "tim1", addr: 0x5c00104c, bit: 0 },
    { name: "wwdg1", addr: 0x5c001034, bit: 6 },
  ];
  const groups = groupFreezePeripherals(peripherals);
  assert.deepEqual(
    groups.map((g) => g.category),
    ["watchdog", "timer", "comms"],
  );
  assert.deepEqual(
    groups[0].items.map((i) => i.name),
    ["iwdg1", "wwdg1"],
  );
  assert.deepEqual(
    groups[1].items.map((i) => i.name),
    ["tim1", "tim2", "tim15"],
  );
  const presets = quickFreezePresets(peripherals);
  assert.deepEqual(presets.watchdogs, ["iwdg1", "wwdg1"]);
  assert.deepEqual(presets.advancedTimers, ["tim1"]);
});

test("memory map baseline, region deltas, file deltas, and treemap tree compute accurately", () => {
  const prevMap = {
    flashBytes: 10240,
    ramBytes: 2048,
    regions: [
      {
        name: "FLASH",
        kind: "flash",
        start: 0x08000000,
        end: 0x08100000,
        size: 1048576,
        usedBytes: 10240,
        sections: [".text"],
      },
      {
        name: "DTCM",
        kind: "ram",
        start: 0x20000000,
        end: 0x20020000,
        size: 131072,
        usedBytes: 2048,
        sections: [".data"],
      },
    ],
    sections: [],
    symbols: [
      {
        name: "control_loop",
        address: "0x08000100",
        rawAddress: 0x08000100,
        size: 800,
        kind: "func",
        region: "FLASH",
        memoryKind: "flash",
        file: "/ws/src/motor.cpp",
        line: 42,
      },
      {
        name: "g_motor",
        address: "0x20000000",
        rawAddress: 0x20000000,
        size: 512,
        kind: "object",
        region: "DTCM",
        memoryKind: "ram",
        file: "/ws/src/motor.cpp",
        line: 10,
      },
    ],
  };
  const baseline = buildBaselineFromMap(prevMap, 1000, "/ws");

  const nextSymbols = [
    { ...prevMap.symbols[0], size: 1200 },
    { ...prevMap.symbols[1], size: 256 },
  ];

  assert.equal(regionDelta("FLASH", 10640, baseline), 400);
  assert.equal(formatDeltaBytes(400), "+400 B");
  assert.equal(formatDeltaBytes(-2048), "-2.0 KB");
  assert.equal(formatBytes(1024 * 1024), "1.00 MB");

  const deltas = computeFileDeltas(nextSymbols, baseline, "/ws", "all");
  assert.equal(deltas[0].file, "src/motor.cpp");
  assert.equal(deltas[0].delta, 144); // (1200+256) - (800+512)

  const tree = buildTreemapTree(nextSymbols, "/ws");
  const srcNode = tree.children?.find((c) => c.name === "src");
  const fileNode = srcNode?.children?.find((c) => c.name === "motor.cpp");
  assert.equal(fileNode?.children?.length, 2);
});

test("matchSelectedProbeId resolves auto, exact discovered probe, and custom fallback", () => {
  const probes = [
    {
      id: "jlink:12345",
      kind: "jlink",
      selector: "12345",
      label: "J-Link (12345)",
      transport: "usb",
    },
    { id: "xrdap:usb:abc", kind: "xrdap", selector: "usb:abc", label: "XR-DAP", transport: "usb" },
  ];
  assert.equal(matchSelectedProbeId(probes, null, null), "auto");
  assert.equal(matchSelectedProbeId(probes, "auto", ""), "auto");
  assert.equal(matchSelectedProbeId(probes, null, "12345"), "jlink:12345");
  assert.equal(matchSelectedProbeId(probes, "jlink", "12345"), "jlink:12345");
  assert.equal(
    matchSelectedProbeId(probes, "xrdap", "tcp:10.0.0.2:3241"),
    "custom:xrdap:tcp:10.0.0.2:3241",
  );
});
