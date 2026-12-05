import { strict as assert } from "node:assert";
import test from "node:test";
import { buildLocalPinExpression } from "../offlineSymbolsCore";

test("pins static locals symbolically without stack warning", () => {
  const res = buildLocalPinExpression({
    name: "s_counter",
    evaluateName: "s_counter",
    type: "uint32_t",
    memoryReference: "0x20000100",
    resolvedStatic: "g_or_static_counter",
  });
  assert.deepEqual(res, {
    expr: "g_or_static_counter",
    isStackPin: false,
  });
});

test("pins stack locals as typed pointer cast with frame lifetime warning", () => {
  const res = buildLocalPinExpression({
    name: "err",
    evaluateName: "err",
    type: "int32_t",
    memoryReference: "0x20004ff0",
    resolvedStatic: null,
  });
  assert.ok(res !== null);
  assert.equal(res.expr, "*(int32_t*)0x20004ff0");
  assert.equal(res.isStackPin, true);
  assert.ok(res.warning?.includes("stack frame"));
});

test("returns null for locals without a memory address or type", () => {
  assert.equal(
    buildLocalPinExpression({
      name: "reg_only",
      type: "uint32_t",
      memoryReference: null,
      resolvedStatic: null,
    }),
    null,
  );
  assert.equal(
    buildLocalPinExpression({
      name: "untyped",
      type: "",
      memoryReference: "0x20004ff0",
      resolvedStatic: null,
    }),
    null,
  );
});
