import { randomUUID } from "node:crypto";
import { EventEmitter } from "events";
import WebSocket from "ws";
import {
  type DaemonChannel,
  type HaltdDiagnostic,
  PreviewWatch,
  type RecordingStateNotification,
  readDaemonIdentity,
  type SessionDisconnectedNotification,
  type WatchInfo,
  type WatchValue,
  WIRE,
} from "./shared/protocol";

export type {
  HaltdDiagnostic,
  RecordingStateNotification,
  SessionDisconnectedNotification,
  WatchInfo,
  WatchValue,
};

export const BACKEND_PORT = 47110;
const RECONNECT_MS = 1000;
const FATAL_RECONNECT_MS = 5000;

export interface IdentityExpectation {
  protocolVersion?: number;
  getBuildId?: () => string | undefined;
}

export class BackendRpcError extends Error {
  constructor(
    message: string,
    readonly rpcCode: number,
    readonly haltd?: HaltdDiagnostic,
  ) {
    super(message);
    this.name = "BackendRpcError";
  }
}

export interface WsCloseInfo {
  code: number;
  reason: string;
  error?: string;
  expected: boolean;
}

interface Pending {
  resolve: (value: unknown) => void;
  reject: (reason: Error) => void;
}

/** JSON-RPC over the backend's WebSocket. Emits "open", "close", "update", "rtt", "recordState", and "disconnected". */
export class DataClient extends EventEmitter {
  private socket: WebSocket | undefined;
  previewWatch?: PreviewWatch;
  private connectedChannel?: DaemonChannel;
  get channel(): DaemonChannel | undefined {
    return this.connectedChannel;
  }
  /** Known channel even before the WebSocket opens (falls back to configured channel). */
  get channelKind(): DaemonChannel | undefined {
    return this.connectedChannel ?? this.expectedChannel;
  }

  private nextId = 1;
  private readonly pending = new Map<number, Pending>();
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

  get connected(): boolean {
    return this.connectedChannel !== undefined && this.socket?.readyState === WebSocket.OPEN;
  }

  start(): void {
    this.wanted = true;
    if (!this.socket) {
      this.open();
    }
  }

  stop(): void {
    this.wanted = false;
    clearTimeout(this.timer);
    this.socket?.close();
  }

  /** Ensure the daemon is running and the WebSocket connection is open. */
  async ensureConnected(timeoutMs = 5000): Promise<void> {
    if (this.connected) {
      return;
    }
    this.wanted = true;
    if (this.ensureDaemon) {
      if (!this.ensureInFlight) {
        this.ensureInFlight = this.ensureDaemon().finally(() => {
          this.ensureInFlight = undefined;
        });
      }
      await this.ensureInFlight;
    }
    if (this.connected) {
      return;
    }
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
      if (this.connected) {
        resolve();
        return;
      }
      const onOpen = () => {
        cleanup();
        resolve();
      };
      const onIdentityError = (err: Error) => {
        cleanup();
        reject(err);
      };
      const timer = setTimeout(() => {
        cleanup();
        reject(new Error("timed out connecting to haltd daemon"));
      }, timeoutMs);
      const cleanup = () => {
        clearTimeout(timer);
        this.off("open", onOpen);
        this.off("identityError", onIdentityError);
      };
      this.on("open", onOpen);
      this.on("identityError", onIdentityError);
    });
  }

  private open(): void {
    const socket = new WebSocket(`ws://127.0.0.1:${this.port}/ws`);
    this.socket = socket;
    this.connectedChannel = undefined;
    let lastSocketError: string | undefined;
    let fatalIdentityError: Error | undefined;
    socket.on("open", async () => {
      try {
        const identity = await readDaemonIdentity(`http://127.0.0.1:${this.port}/api/identity`);
        if (this.socket !== socket || !this.wanted || socket.readyState !== WebSocket.OPEN) return;
        if (this.expectedChannel && this.expectedChannel !== identity.channel) {
          throw new Error(
            `Haltd channel mismatch: expected ${this.expectedChannel}, got ${identity.channel} (PID ${identity.pid})`,
          );
        }
        const wantProto = this.identityExpectation?.protocolVersion;
        if (wantProto !== undefined && identity.protocolVersion !== wantProto) {
          throw new Error(
            `Running Haltd daemon protocol v${identity.protocolVersion} (PID ${identity.pid}, build ${identity.buildId || "unknown"}) is incompatible with expected protocol v${wantProto}; stop the old daemon and retry`,
          );
        }
        const wantBuild = this.identityExpectation?.getBuildId?.();
        if (wantBuild && identity.buildId && identity.buildId !== wantBuild) {
          throw new Error(
            `Running Haltd daemon build ${identity.buildId} (PID ${identity.pid}) does not match expected ${wantBuild}; stop the old daemon and retry`,
          );
        }
        this.connectedChannel = identity.channel;
        if (identity.channel === "preview") {
          this.previewWatch = new PreviewWatch(
            this,
            (values) => this.emit("update", values),
            `ide-${randomUUID()}`,
          );
        }
      } catch (error) {
        fatalIdentityError = error instanceof Error ? error : new Error(String(error));
        lastSocketError = fatalIdentityError.message;
        this.emit("identityError", fatalIdentityError);
        socket.close();
        return;
      }
      this.emit("open");
    });
    socket.on("message", (data, isBinary) => {
      if (!isBinary) {
        this.onText(data.toString());
      } else {
        this.onBinary(data as Buffer);
      }
    });
    // "close" always follows, so capture the underlying error for diagnostics.
    socket.on("error", (err) => {
      lastSocketError = err instanceof Error ? err.message : String(err);
    });
    socket.on("close", (code, reason) => {
      if (this.socket !== socket) return;
      this.previewWatch?.reset();
      this.previewWatch = undefined;
      this.socket = undefined;
      this.connectedChannel = undefined;
      for (const request of this.pending.values()) {
        request.reject(new Error("connection lost"));
      }
      this.pending.clear();
      const closeInfo: WsCloseInfo = {
        code,
        reason: reason.toString("utf8"),
        error: lastSocketError,
        expected: !this.wanted,
      };
      this.emit("close", closeInfo);
      if (this.wanted && !this.socket) {
        const delay = fatalIdentityError ? FATAL_RECONNECT_MS : RECONNECT_MS;
        this.timer = setTimeout(() => this.open(), delay);
      }
    });
  }

  /** Only terminal bytes are of interest here; plots live in the web page. */
  private onBinary(frame: Buffer): void {
    if (frame[0] === WIRE.KIND_RTT) {
      this.emit("rtt", frame[4], frame.subarray(9, 9 + frame.readUInt32LE(5)));
    }
  }

  private onText(text: string): void {
    const message = JSON.parse(text);
    if (message.method === "watch.update") {
      if (!this.previewWatch) this.emit("update", message.params.values as WatchValue[]);
      return;
    }
    if (message.method === "record.stateChanged") {
      this.emit("recordState", message.params as RecordingStateNotification);
      return;
    }
    if (message.method === "session.disconnected") {
      this.emit("disconnected", message.params as SessionDisconnectedNotification);
      return;
    }
    const request = this.pending.get(message.id);
    if (!request) {
      return;
    }
    this.pending.delete(message.id);
    if (message.error) {
      const rpcCode = typeof message.error.code === "number" ? message.error.code : -32000;
      const haltd = message.error.data as HaltdDiagnostic | undefined;
      request.reject(
        new BackendRpcError(String(message.error.message ?? "RPC error"), rpcCode, haltd),
      );
    } else {
      request.resolve(message.result);
    }
  }

  watchCall<T>(method: string, params: object = {}): Promise<T> {
    return this.previewWatch
      ? this.previewWatch.dispatch<T>(method, params)
      : this.call<T>(method, params);
  }

  call<T>(method: string, params: object = {}): Promise<T> {
    if (!this.connected) {
      return Promise.reject(new Error("the haltd backend is not connected"));
    }
    const id = this.nextId++;
    this.socket!.send(JSON.stringify({ jsonrpc: "2.0", id, method, params }));
    return new Promise<T>((resolve, reject) => {
      this.pending.set(id, { resolve: resolve as (value: unknown) => void, reject });
    });
  }
}
