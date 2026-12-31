import { afterEach, expect, it, vi } from "vitest";
import { connectOperator, operator } from "./operator";

afterEach(() => vi.unstubAllGlobals());

it("consumes a URL fragment once and never replays it across a reconnect", async () => {
  const window = new EventTarget();
  vi.stubGlobal("window", Object.assign(window, { parent: window }));
  vi.stubGlobal("location", { href: "http://localhost/timeline?lang=en#operator=private" });
  const replaceState = vi.fn();
  vi.stubGlobal("history", { replaceState });
  const binding = { sessionId: "session", generation: 1, firmwareDigest: "A" };
  const call = vi.fn().mockResolvedValue(binding);
  let connect!: (ok: boolean) => void;
  const dispose = connectOperator(
    {
      call,
      isConnected: true,
      subscribeConnection: (cb) => {
        connect = cb;
        return () => {};
      },
      subscribeDisconnected: () => () => {},
    },
    vi.fn(),
  );
  expect(String(replaceState.mock.calls[0][2])).toBe("http://localhost/timeline?lang=en");
  connect(true);
  await Promise.resolve();
  expect(operator.value).toEqual(binding);
  connect(false);
  connect(true);
  expect(operator.value).toBeNull();
  expect(call.mock.calls).toEqual([["operator.pair", { key: "private" }]]);
  dispose();
});
