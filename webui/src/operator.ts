import { signal } from "@preact/signals";
import type { Client } from "./client";
import type { BrokerStatus, OperatorBinding } from "./protocol";

// Only the server holds authority. The UI retains the target stamp, never the key.
export const operator = signal<OperatorBinding | null>(null);

export function matchesBinding(op: OperatorBinding, status: BrokerStatus) {
  return (
    status.owner?.role === "dap" &&
    op.sessionId === status.sessionId &&
    op.generation === status.generation &&
    op.firmwareDigest === status.target?.firmwareDigest
  );
}

export function pairedFor(status: BrokerStatus) {
  const op = operator.peek();
  if (op && !matchesBinding(op, status)) {
    operator.value = null;
    throw new Error("Operator session changed");
  }
  return op;
}

export function connectOperator(
  client: Pick<Client, "call" | "isConnected" | "subscribeConnection" | "subscribeDisconnected">,
  report: (message: string) => void,
) {
  const url = new URL(location.href);
  let ticket = new URLSearchParams(url.hash.slice(1)).get("operator");
  if (ticket) {
    url.hash = "";
    history.replaceState(history.state, "", url);
  }
  let revision = 0;
  const pair = async (key: string) => {
    const rev = ++revision;
    operator.value = null;
    try {
      const binding = await client.call<OperatorBinding>("operator.pair", { key });
      if (rev === revision) operator.value = binding;
    } catch (error) {
      if (rev === revision) report(String(error));
    }
  };
  function clear() {
    revision++;
    operator.value = null;
  }
  const host = (event: MessageEvent) => {
    if (
      window.parent === window ||
      event.source !== window.parent ||
      event.data?.type !== "haltd:operator"
    )
      return;
    const key = event.data.key;
    if (!key) clear();
    else if (client.isConnected && typeof key === "string") void pair(key);
  };
  window.addEventListener("message", host);
  const off = client.subscribeConnection((connected) => {
    if (!connected) return clear();
    if (ticket) {
      void pair(ticket);
      ticket = null;
    } else if (window.parent !== window)
      window.parent.postMessage({ type: "haltd:operator-request" }, "*");
  });
  const disconnect = client.subscribeDisconnected(clear);
  return () => {
    off();
    disconnect();
    clear();
    window.removeEventListener("message", host);
  };
}
