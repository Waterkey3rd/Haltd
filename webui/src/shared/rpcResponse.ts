import { BackendRpcError } from "./rpcError";

export interface PendingRpc {
  resolve: (value: unknown) => void;
  reject: (reason: Error) => void;
}

export function sendRpcRequest<T>(
  socket: { send(text: string): void },
  pending: Map<number, PendingRpc>,
  id: number,
  method: string,
  params: object,
): Promise<T> {
  const text = JSON.stringify({ jsonrpc: "2.0", id, method, params });
  const result = new Promise<T>((resolve, reject) => {
    pending.set(id, { resolve: resolve as PendingRpc["resolve"], reject });
  });
  // Register before send, but keep local transport errors synchronous.
  try {
    socket.send(text);
  } catch (error) {
    // A reentrant reply or disconnect may already have settled this request.
    if (pending.delete(id)) throw error;
  }
  return result;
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
