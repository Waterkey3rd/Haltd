import { EventEmitter } from "events";
import WebSocket from "ws";
import { DEFAULT_HTTP_PORT as BACKEND_PORT } from "./channelConfig";
import {
  BackendRpcError,
  type DaemonChannel,
  type HaltdDiagnostic,
  type OperatorBinding,
  type PendingRpc,
  readDaemonIdentity,
  type SessionDisconnectedNotification,
  sendRpcRequest,
  settleRpcResponse,
  WIRE,
} from "./shared/protocol";

export type { HaltdDiagnostic, SessionDisconnectedNotification };
export { BACKEND_PORT, BackendRpcError };

const RECONNECT_MS = 1000;
const FATAL_RECONNECT_MS = 5000;

export interface IdentityExpectation {
  protocolVersion?: number;
  getBuildId?: () => string | undefined;
}

export interface WsCloseInfo {
  code: number;
  reason: string;
  error?: string;
  expected: boolean;
}

/** JSON-RPC over the backend's WebSocket. Emits "open", "close", "rtt", and "disconnected". */
export class DataClient extends EventEmitter {
  private socket: WebSocket | undefined;
  private connectedChannel?: DaemonChannel;
  private nextId = 1;
  private readonly pending = new Map<number, PendingRpc>();
  private wanted = false;
  private timer: NodeJS.Timeout | undefined;
  private ensureInFlight: Promise<void> | undefined;

  constructor(
    private readonly ensureDaemon?: () => Promise<void>,
    private readonly port: number = BACKEND_PORT,
    private readonly expectedChannel?: DaemonChannel,
    private readonly identityExpectation?: IdentityExpectation,
  ) {
    super();
  }

  get channel(): DaemonChannel | undefined {
    return this.connectedChannel;
  }
  get channelKind(): DaemonChannel | undefined {
    return this.connectedChannel ?? this.expectedChannel;
  }
  get connected(): boolean {
    return this.connectedChannel !== undefined && this.socket?.readyState === WebSocket.OPEN;
  }

  start(): void {
    this.wanted = true;
    if (!this.socket) this.open();
  }

  stop(): void {
    this.wanted = false;
    clearTimeout(this.timer);
    this.socket?.close();
  }

  async ensureConnected(timeoutMs = 5000): Promise<void> {
    if (this.connected) return;
    this.wanted = true;
    if (this.ensureDaemon) {
      this.ensureInFlight ??= this.ensureDaemon().finally(() => {
        this.ensureInFlight = undefined;
      });
      await this.ensureInFlight;
    }
    if (this.connected) return;
    clearTimeout(this.timer);
    this.timer = undefined;
    if (
      !this.socket ||
      this.socket.readyState === WebSocket.CLOSED ||
      this.socket.readyState === WebSocket.CLOSING
    ) {
      this.open();
    }
    await new Promise<void>((resolve, reject) => {
      if (this.connected) return resolve();
      const cleanup = () => {
        clearTimeout(timer);
        this.off("open", onOpen);
        this.off("identityError", onErr);
      };
      const onOpen = () => {
        cleanup();
        resolve();
      };
      const onErr = (err: Error) => {
        cleanup();
        reject(err);
      };
      const timer = setTimeout(() => {
        cleanup();
        reject(new Error("timed out connecting to haltd daemon"));
      }, timeoutMs);
      this.on("open", onOpen);
      this.on("identityError", onErr);
    });
  }

  private binding?: Promise<OperatorBinding>;
  private operatorKey?: string;

  setOperator(key?: string) {
    this.binding = undefined;
    this.operatorKey = key;
    this.emit("operator", this.operatorMessage());
  }

  get hasOperator() {
    return Boolean(this.operatorKey);
  }

  operatorMessage() {
    return { type: "haltd:operator", key: this.operatorKey };
  }

  async operatorCall<T>(
    method: "stream.send" | "svd.list" | "svd.read",
    params: object = {},
  ): Promise<T> {
    if (!this.operatorKey) throw new Error("No active Haltd operator session");
    this.binding ??= this.call<OperatorBinding>("operator.pair", { key: this.operatorKey });
    const pending = this.binding;
    try {
      const stamp = await pending;
      if (this.binding !== pending) throw new Error("Haltd session changed");
      return this.call<T>(method, { ...params, ...stamp });
    } catch (error) {
      if (this.binding === pending) this.binding = undefined;
      throw error;
    }
  }

  private open(): void {
    const socket = new WebSocket(`ws://127.0.0.1:${this.port}/ws`);
    this.socket = socket;
    this.connectedChannel = undefined;
    let lastError: string | undefined;
    let fatal: Error | undefined;
    socket.on("open", async () => {
      try {
        const id = await readDaemonIdentity(`http://127.0.0.1:${this.port}/api/identity`);
        if (this.socket !== socket || !this.wanted || socket.readyState !== WebSocket.OPEN) return;
        if (this.expectedChannel && this.expectedChannel !== id.channel) {
          throw new Error(
            `Haltd channel mismatch: expected ${this.expectedChannel}, got ${id.channel} (PID ${id.pid})`,
          );
        }
        const wantProto = this.identityExpectation?.protocolVersion;
        if (wantProto !== undefined && id.protocolVersion !== wantProto) {
          throw new Error(
            `Running Haltd daemon protocol v${id.protocolVersion} (PID ${id.pid}, build ${id.buildId || "unknown"}) is incompatible with expected protocol v${wantProto}`,
          );
        }
        const wantBuild = this.identityExpectation?.getBuildId?.();
        if (wantBuild && id.buildId && id.buildId !== wantBuild) {
          throw new Error(
            `Running Haltd daemon build ${id.buildId} (PID ${id.pid}) does not match expected ${wantBuild}`,
          );
        }
        this.connectedChannel = id.channel;
      } catch (err) {
        fatal = err instanceof Error ? err : new Error(String(err));
        lastError = fatal.message;
        this.emit("identityError", fatal);
        socket.close();
        return;
      }
      this.emit("open");
    });
    socket.on("message", (data, isBinary) => {
      if (!isBinary) {
        const msg = JSON.parse(data.toString());
        if (msg.method === "session.disconnected") {
          this.setOperator();
          this.emit("disconnected", msg.params as SessionDisconnectedNotification);
        } else {
          settleRpcResponse(this.pending, msg, "BackendRpcError");
        }
      } else {
        const frame = data as Buffer;
        if (frame[0] === WIRE.KIND_RTT) {
          this.emit("rtt", frame[4], frame.subarray(9, 9 + frame.readUInt32LE(5)));
        }
      }
    });
    socket.on("error", (err) => {
      lastError = err instanceof Error ? err.message : String(err);
    });
    socket.on("close", (code, reason) => {
      if (this.socket !== socket) return;
      this.socket = undefined;
      this.binding = undefined;
      this.connectedChannel = undefined;
      for (const req of this.pending.values()) req.reject(new Error("connection lost"));
      this.pending.clear();
      this.emit("close", {
        code,
        reason: reason.toString("utf8"),
        error: lastError,
        expected: !this.wanted,
      } satisfies WsCloseInfo);
      if (this.wanted && !this.socket) {
        this.timer = setTimeout(() => this.open(), fatal ? FATAL_RECONNECT_MS : RECONNECT_MS);
      }
    });
  }

  call<T>(method: string, params: object = {}): Promise<T> {
    if (!this.connected) return Promise.reject(new Error("the haltd backend is not connected"));
    return sendRpcRequest<T>(this.socket!, this.pending, this.nextId++, method, params);
  }
}
