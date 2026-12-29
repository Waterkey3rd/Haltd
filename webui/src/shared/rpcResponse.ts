import { BackendRpcError } from "./rpcError";

export interface PendingRpc {
  resolve: (value: unknown) => void;
  reject: (reason: Error) => void;
}

interface RpcMessage {
  id?: unknown;
  method?: unknown;
  result?: unknown;
  error?: Parameters<typeof BackendRpcError.from>[0];
}

export function settleRpcResponse(
  pending: Map<number, PendingRpc>,
  message: RpcMessage,
  errorName: "Error" | "BackendRpcError",
): void {
  // A peer request can use the same id as one of our outgoing requests.
  if (message.method !== undefined || typeof message.id !== "number") return;
  const request = pending.get(message.id);
  if (!request) return;
  pending.delete(message.id);
  if (message.error) {
    const error = BackendRpcError.from(message.error);
    error.name = errorName;
    request.reject(error);
  } else {
    request.resolve(message.result);
  }
}
