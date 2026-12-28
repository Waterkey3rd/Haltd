import { strict as assert } from "node:assert";
import test from "node:test";
import { PreviewStops, parseTuneBounds } from "../previewSession";

test("cancel ack cannot manufacture a stop, duplicate stop and old frames are ignored", () => {
  const state = new PreviewStops();
  assert.equal(state.stop(1), true);
  state.begin("stackTrace", 9);
  state.begin("next", 10);
  assert.equal(state.acknowledged(9), false);
  state.continued();
  assert.equal(state.acknowledged(10), true);
  assert.equal(state.stop(1), false);
  assert.equal(state.stop(2), true);
  assert.equal(state.acknowledged(10), false);
  assert.equal(state.frameReply(9), false);
  assert.equal(state.stop(2), false);
  state.begin("stackTrace", 11);
  assert.equal(state.frameReply(11), true);
  state.end();
  assert.equal(state.stop(3), false);
});
test("DAP bounds require explicit finite values, interval and expiry", () => {
  assert.deepEqual(parseTuneBounds("0, 2, 250, 30", 0), {
    minValue: 0,
    maxValue: 2,
    minIntervalNs: 250000000,
    ttlNs: 30000000000,
  });
  for (const text of ["1,2,30,60", "0,2,0,60", "0,2,30,0", "0,2,30,Infinity", ",2,10,1"])
    assert.equal(parseTuneBounds(text, 0), undefined);
});
