import { strict as assert } from "node:assert";
import * as path from "node:path";
import test from "node:test";
import {
  findYamlDeviceMatches,
  resolveTaskBuildCommand,
  resolveWorkspacePath,
  toWorkspaceRelativePath,
} from "../projectConfigCore";

test("findYamlDeviceMatches locates target.device spans while respecting quotes and comments", () => {
  const yaml = [
    "# Team config",
    "target:",
    '  device: "STM32H723VG" # trailing comment',
    "  elf: build/fw.elf",
    "debug:",
    "  freezeOnHalt:",
    "    - tim1",
    "  device: IGNORED_OTHER_SECTION",
    "probe: { kind: jlink, device: IGNORED_FLOW }",
  ].join("\n");

  const matches = findYamlDeviceMatches(yaml);
  assert.equal(matches.length, 1);
  assert.equal(matches[0].value, "STM32H723VG");
  assert.equal(matches[0].line, 2);
  assert.equal(
    yaml.split("\n")[2].slice(matches[0].valueStartCol, matches[0].valueEndCol),
    '"STM32H723VG"',
  );

  const singleQuoted = "target:\n  device: 'STM32G474RE'\n";
  assert.equal(findYamlDeviceMatches(singleQuoted)[0]?.value, "STM32G474RE");
});

test("resolveWorkspacePath and toWorkspaceRelativePath normalize workspace variables", () => {
  const root = path.resolve("/tmp/haltd-ws");
  assert.equal(
    resolveWorkspacePath(root, "${workspaceFolder}/build/app.elf"),
    path.join(root, "build", "app.elf"),
  );
  assert.equal(toWorkspaceRelativePath(root, path.join(root, "build", "app.elf")), "build/app.elf");
  assert.equal(toWorkspaceRelativePath(root, "/opt/other/fw.elf"), "/opt/other/fw.elf");
});

test("resolveTaskBuildCommand extracts command+args from tasks.json with comments and rejects unresolved vars", () => {
  const tasksJson = `{
    // Build task
    "version": "2.0.0",
    "tasks": [
      { "label": "CMake: build", "command": "cmake", "args": ["--build", "build"] },
      { "label": "Dynamic", "command": "make", "args": ["\${file}"] }
    ]
  }`;
  assert.equal(resolveTaskBuildCommand(tasksJson, "CMake: build"), "cmake --build build");
  assert.equal(resolveTaskBuildCommand(tasksJson, "Dynamic"), undefined);
  assert.equal(resolveTaskBuildCommand(tasksJson, "Missing"), undefined);
  assert.equal(resolveTaskBuildCommand("{bad json", "CMake: build"), undefined);
  assert.equal(resolveTaskBuildCommand(undefined, "CMake: build"), undefined);
});
