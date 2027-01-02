import { strict as assert } from "node:assert";
import test from "node:test";
import { StopTracker } from "../brokerSession";

test("cancel ack cannot manufacture a stop, duplicate stop and old frames are ignored", () => {
  const state = new StopTracker();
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
