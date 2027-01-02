import assert from "node:assert/strict";
import test from "node:test";
import { footerLayout } from "../ui/model.mjs";

test("a few supplementary fields fit on a compact line", () => {
  const layout = footerLayout(760, 3, false);
  assert.equal(layout.columns, 3);
  assert.equal(layout.height, 28);
});

test("more fields wrap into compact rows as the image gets narrower", () => {
  const wide = footerLayout(760, 8, true);
  const narrow = footerLayout(348, 8, true);
  assert.equal(wide.columns, 6);
  assert.equal(wide.height, 41);
  assert.equal(narrow.columns, 2);
  assert.equal(narrow.height, 69);
});
