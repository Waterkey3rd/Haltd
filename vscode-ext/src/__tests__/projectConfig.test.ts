import { strict as assert } from "node:assert";
import * as fs from "node:fs";
import * as os from "node:os";
import * as path from "node:path";
import test from "node:test";
import {
  ensureHaltdGitignore,
  findYamlDeviceMatches,
  loadWorkspaceHaltdConfig,
  parseHaltdProjectYaml,
  syncLegacyVscodeToHaltd,
  upsertHaltdProjectYaml,
} from "../projectConfigCore";

function makeTempWorkspace(prefix: string): string {
  return fs.mkdtempSync(path.join(os.tmpdir(), `haltd-vsc-cfg-${prefix}-`));
}

test("parses indented and flow-style project.yaml and merges local.yaml overrides", () => {
  const ws = makeTempWorkspace("merge");
  try {
    fs.mkdirSync(path.join(ws, ".haltd"), { recursive: true });
    fs.writeFileSync(
      path.join(ws, ".haltd", "project.yaml"),
      `# Team config
target:
  device: "STM32H723VG" # comment
  elf: build/fw.elf
  interface: SWD
  speed: 4000
  flash: changed
build: { command: "cmake --build build" }
svd: custom.svd
`,
      "utf8",
    );
    fs.writeFileSync(
      path.join(ws, ".haltd", "local.yaml"),
      `target:
  speed: 12000
  serial: 99887766
  dll: "/opt/jlink/libjlinkarm.so"
`,
      "utf8",
    );

    const parsed = parseHaltdProjectYaml(
      fs.readFileSync(path.join(ws, ".haltd", "project.yaml"), "utf8"),
    );
    assert.equal(parsed.device, "STM32H723VG");
    assert.equal(parsed.buildCommand, "cmake --build build");

    const loaded = loadWorkspaceHaltdConfig(ws);
    assert.equal(loaded.device, "STM32H723VG");
    assert.equal(loaded.speed, 12000);
    assert.equal(loaded.serial, "99887766");
    assert.equal(loaded.probeSelector, "99887766");
    assert.equal(loaded.dll, "/opt/jlink/libjlinkarm.so");
    assert.equal(loaded.elf, path.resolve(ws, "build/fw.elf"));
    assert.equal(loaded.svd, path.resolve(ws, "custom.svd"));
  } finally {
    fs.rmSync(ws, { recursive: true, force: true });
  }
});

test("syncLegacyVscodeToHaltd creates .haltd/project.yaml, separates local.yaml, and writes .gitignore", () => {
  const ws = makeTempWorkspace("legacy-fresh");
  try {
    fs.mkdirSync(path.join(ws, ".vscode"), { recursive: true });
    fs.writeFileSync(
      path.join(ws, ".vscode", "launch.json"),
      `{
  // Old 0.8.x launch.json
  "version": "0.2.0",
  "configurations": [
    {
      "name": "Haltd: Build & Debug",
      "type": "haltd",
      "request": "launch",
      "device": "STM32G474RE",
      "interface": "SWD",
      "speed": 8000,
      "elf": "\${workspaceFolder}/build/foc.elf",
      "serial": 445566,
      "dll": "/opt/segger/libjlinkarm.so",
      "preLaunchTask": "CMake: build"
    }
  ]
}
`,
      "utf8",
    );
    fs.writeFileSync(
      path.join(ws, ".vscode", "tasks.json"),
      `{
  "version": "2.0.0",
  "tasks": [
    { "label": "CMake: build", "command": "cmake", "args": ["--build", "build"] }
  ]
}
`,
      "utf8",
    );

    const first = syncLegacyVscodeToHaltd(ws);
    assert.equal(first.synced, true);
    assert.equal(first.createdProjectYaml, true);
    assert.equal(first.createdLocalYaml, true);

    const projectText = fs.readFileSync(path.join(ws, ".haltd", "project.yaml"), "utf8");
    assert.ok(projectText.includes('device: "STM32G474RE"'));
    assert.ok(projectText.includes('elf: "build/foc.elf"'));
    assert.ok(!projectText.includes("445566"));
    assert.ok(!projectText.includes("/opt/segger"));

    const localText = fs.readFileSync(path.join(ws, ".haltd", "local.yaml"), "utf8");
    assert.ok(localText.includes("probe:"));
    assert.ok(localText.includes('selector: "445566"'));
    assert.ok(!localText.includes("target:"));
    assert.ok(localText.includes('dll: "/opt/segger/libjlinkarm.so"'));

    const gitignore = fs.readFileSync(path.join(ws, ".haltd", ".gitignore"), "utf8");
    for (const entry of ["recordings/", "runs/", "state.json", "local.yaml"]) {
      assert.ok(gitignore.split(/\r?\n/).some((line) => line.trim() === entry));
    }

    const loaded = loadWorkspaceHaltdConfig(ws);
    assert.equal(loaded.device, "STM32G474RE");
    assert.equal(loaded.family, "stm32g4");
    assert.equal(loaded.buildCommand, "cmake --build build");
    assert.equal(loaded.serial, "445566");
    assert.equal(loaded.probeSelector, "445566");

    // Re-running is an idempotent no-op.
    const second = syncLegacyVscodeToHaltd(ws);
    assert.equal(second.synced, false);
  } finally {
    fs.rmSync(ws, { recursive: true, force: true });
  }
});

test("syncLegacyVscodeToHaltd non-destructively enriches existing 0.8.x project.yaml without overwriting comments or debug sections", () => {
  const ws = makeTempWorkspace("legacy-partial");
  try {
    fs.mkdirSync(path.join(ws, ".vscode"), { recursive: true });
    fs.mkdirSync(path.join(ws, ".haltd"), { recursive: true });
    fs.writeFileSync(
      path.join(ws, ".haltd", "project.yaml"),
      `# Custom team rules
debug:
  freezeOnHalt: [iwdg1]
recording:
  retentionSecs: 300
`,
      "utf8",
    );
    fs.writeFileSync(
      path.join(ws, ".vscode", "launch.json"),
      JSON.stringify({
        configurations: [
          {
            name: "Haltd",
            type: "haltd",
            request: "launch",
            device: "STM32F103C8",
            elf: "${workspaceFolder}/build/motor.elf",
          },
        ],
      }),
      "utf8",
    );

    const res = syncLegacyVscodeToHaltd(ws);
    assert.equal(res.synced, true);
    assert.equal(res.updatedProjectYaml, true);

    const merged = fs.readFileSync(path.join(ws, ".haltd", "project.yaml"), "utf8");
    assert.ok(merged.includes("# Custom team rules"));
    assert.ok(merged.includes("freezeOnHalt: [iwdg1]"));
    assert.ok(merged.includes('device: "STM32F103C8"'));
    assert.ok(merged.includes('elf: "build/motor.elf"'));

    ensureHaltdGitignore(ws);
    ensureHaltdGitignore(ws);
    const matches = findYamlDeviceMatches(merged);
    assert.equal(matches.length, 1);
    assert.equal(matches[0].value, "STM32F103C8");

    const overwritten = upsertHaltdProjectYaml(merged, {
      device: "STM32H743ZI",
      overwriteExisting: true,
    });
    assert.ok(overwritten.changed);
    assert.ok(overwritten.text.includes('device: "STM32H743ZI"'));
  } finally {
    fs.rmSync(ws, { recursive: true, force: true });
  }
});

test("supports probe.kind/selector (mDNS & alphanumeric serials) and prioritizes probe.* over target.*", () => {
  const ws = makeTempWorkspace("probe-section");
  try {
    fs.mkdirSync(path.join(ws, ".haltd"), { recursive: true });
    fs.writeFileSync(
      path.join(ws, ".haltd", "project.yaml"),
      `target:
  device: STM32G474RE
  elf: build/fw.elf
`,
      "utf8",
    );
    fs.writeFileSync(
      path.join(ws, ".haltd", "local.yaml"),
      `probe:
  kind: xrdap
  selector: "tcp:xrdap-1a2b.local"
target:
  serial: 123456
`,
      "utf8",
    );

    const loaded = loadWorkspaceHaltdConfig(ws);
    assert.equal(loaded.probeKind, "xrdap");
    assert.equal(loaded.probeSelector, "tcp:xrdap-1a2b.local");
    assert.equal(loaded.serial, "tcp:xrdap-1a2b.local");

    fs.writeFileSync(
      path.join(ws, ".haltd", "local.yaml"),
      `probe: { kind: probe-rs, selector: "066EFF32" }\n`,
      "utf8",
    );
    const flowLoaded = loadWorkspaceHaltdConfig(ws);
    assert.equal(flowLoaded.probeKind, "probe-rs");
    assert.equal(flowLoaded.probeSelector, "066EFF32");
    assert.equal(flowLoaded.serial, "066EFF32");
  } finally {
    fs.rmSync(ws, { recursive: true, force: true });
  }
});
