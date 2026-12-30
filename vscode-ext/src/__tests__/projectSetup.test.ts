import { strict as assert } from "node:assert";
import test from "node:test";
import { mergeHaltdLaunchJson, stripJsonComments } from "../projectConfigCore";

test("stripJsonComments preserves strings while removing comments and trailing commas", () => {
  const input = `{
    // line comment
    "url": "http://127.0.0.1:47210", /* block comment */
    "items": [1, 2,],
  }`;
  assert.deepEqual(JSON.parse(stripJsonComments(input)), {
    url: "http://127.0.0.1:47210",
    items: [1, 2],
  });
});

test("mergeHaltdLaunchJson creates thin launch/attach entries and strips legacy target fields", () => {
  const fresh = JSON.parse(mergeHaltdLaunchJson(undefined, { preLaunchTask: "CMake: build" }));
  assert.equal(fresh.configurations.length, 2);
  assert.equal(fresh.configurations[0].type, "haltd");
  assert.equal(fresh.configurations[0].preLaunchTask, "CMake: build");
  assert.equal(fresh.configurations[1].request, "attach");

  const existing = JSON.stringify({
    version: "0.2.0",
    configurations: [
      { name: "Other", type: "node", request: "launch" },
      {
        name: "My Haltd",
        type: "haltd",
        request: "launch",
        device: "STM32F103C8",
        elf: "build/fw.elf",
        speed: 4000,
        customFlag: true,
      },
    ],
  });
  const merged = JSON.parse(mergeHaltdLaunchJson(existing));
  assert.equal(merged.configurations.length, 3);
  assert.equal(merged.configurations[0].type, "node");
  assert.equal(merged.configurations[1].customFlag, true);
  assert.equal(merged.configurations[1].device, undefined);
  assert.equal(merged.configurations[1].elf, undefined);
  assert.equal(merged.configurations[2].request, "attach");
});
