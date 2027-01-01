/** Connection to the backend's data channel (DESIGN §6.2). */

import {
  type DaemonChannel,
  type OperatorBinding,
  readDaemonChannel,
  type SeriesInfo,
  type SessionDisconnectedNotification,
  type WatchValue,
  WIRE,
} from "./protocol";
import { type PendingRpc, sendRpcRequest, settleRpcResponse } from "./shared/rpcResponse";

export type { SeriesInfo };

export interface WorkbenchAction {
  binding: OperatorBinding;
  view: "watch" | "timeline";
  expr: string;
}

export interface TimelineEvent {
  t: number;
  kind: number;
  detail?: unknown;
}

export interface QueryResult {
  unchanged?: boolean;
  raw?: boolean;
  revision: number;
  t0: number;
  t1: number;
  columns: number;
  rawXs?: Float64Array;
  series: Map<number, { min: Float64Array; max: Float64Array }>;
}

export interface SampleBatch {
  seriesId: number;
  ts: Float64Array;
  vs: Float64Array;
}

export interface BytesFramePayload {
  channel: number;
  byteOffset: bigint;
  tNs: bigint;
  clockEpoch: number;
  flags: number;
  data: Uint8Array;
}

export interface SpectrumHarmonic {
  order: number;
  freqHz: number;
  amplitude: number;
}

export interface SpectrumResult {
  seriesId: number;
  bins: number;
  flags: number;
  averages: number;
  dfHz: number;
  fsHz: number;
  f0Hz: number;
  f0Amp: number;
  thd: number;
  harmonics: SpectrumHarmonic[];
  amplitudes: Float32Array;
}

export interface BackendSeriesStats {
  seriesId: number;
  count: number;
  min: number | null;
  max: number | null;
  mean: number | null;
  rms: number | null;
  std: number | null;
  p2p: number | null;
  maxAbsDv: number | null;
  maxDtUs: number;
  hasNan: boolean;
  crossesHalt: boolean;
  nonuniformWarning: boolean;
}

export const SPECTRUM_FLAG_JITTER = 1 << 0;
export const SPECTRUM_FLAG_GAP_TRUNCATED = 1 << 1;
export const SPECTRUM_FLAG_ZERO_PADDED = 1 << 2;

export const EVENT_HALTED = WIRE.EVENT_HALTED;
export const EVENT_RESUMED = WIRE.EVENT_RESUMED;
export const EVENT_RESET = WIRE.EVENT_RESET;
export const EVENT_RELOAD = WIRE.EVENT_RELOAD;
export const EVENT_SAMPLING = WIRE.EVENT_SAMPLING_CHANGED;
export const EVENT_FAULT = WIRE.EVENT_FAULT;
export const EVENT_DISCONNECTED = WIRE.EVENT_DISCONNECTED;

const KIND_SAMPLES = WIRE.KIND_SAMPLES;
const KIND_RTT = WIRE.KIND_RTT;
const KIND_EVENT = WIRE.KIND_EVENT;
const KIND_QUERY = WIRE.KIND_QUERY;
const KIND_QUERY_RAW = WIRE.KIND_QUERY_RAW;
const KIND_QUERY_UNCHANGED = WIRE.KIND_QUERY_UNCHANGED;
const KIND_SPECTRUM = WIRE.KIND_SPECTRUM;
const KIND_BYTES = WIRE.KIND_BYTES;
const RECONNECT_MS = 1000;

export class Client {
  private connectedChannel?: DaemonChannel;
  get channel(): DaemonChannel | undefined {
    return this.connectedChannel;
  }

  get isConnected(): boolean {
    return this.socket !== null && this.socket.readyState === WebSocket.OPEN;
  }

  private socket: WebSocket | null = null;
  private nextId = 1;
  private readonly pending = new Map<number, PendingRpc>();
  private readonly connectionListeners = new Set<(connected: boolean) => void>();
  private readonly rttListeners = new Set<(channel: number, data: Uint8Array) => void>();
  private readonly bytesListeners = new Set<(frame: BytesFramePayload) => void>();
  private readonly eventListeners = new Set<(event: TimelineEvent) => void>();
  private readonly disconnectedListeners = new Set<
    (note: SessionDisconnectedNotification) => void
  >();
  private readonly identityErrorListeners = new Set<(message: string) => void>();

  onWorkbenchAdd?: (action: WorkbenchAction) => void;
  onEvent: (event: TimelineEvent) => void = () => {};
  onRtt: (channel: number, data: Uint8Array) => void = () => {};
  onBytes: (frame: BytesFramePayload) => void = () => {};
  onSamples: (batches: SampleBatch[]) => void = () => {};
  onConnection: (connected: boolean) => void = () => {};
  onIdentityError: (message: string) => void = () => {};
  onDisconnected: (note: SessionDisconnectedNotification) => void = () => {};
  onWatchUpdate: ((values: WatchValue[]) => void) | null = null;

  subscribeConnection(cb: (connected: boolean) => void): () => void {
    this.connectionListeners.add(cb);
    return () => this.connectionListeners.delete(cb);
  }

  subscribeRtt(cb: (channel: number, data: Uint8Array) => void): () => void {
    this.rttListeners.add(cb);
    return () => this.rttListeners.delete(cb);
  }

  subscribeBytes(cb: (frame: BytesFramePayload) => void): () => void {
    this.bytesListeners.add(cb);
    return () => this.bytesListeners.delete(cb);
  }

  subscribeEvent(cb: (event: TimelineEvent) => void): () => void {
    this.eventListeners.add(cb);
    return () => this.eventListeners.delete(cb);
  }

  subscribeDisconnected(cb: (note: SessionDisconnectedNotification) => void): () => void {
    this.disconnectedListeners.add(cb);
    return () => this.disconnectedListeners.delete(cb);
  }

  subscribeIdentityError(cb: (message: string) => void): () => void {
    this.identityErrorListeners.add(cb);
    return () => this.identityErrorListeners.delete(cb);
  }

  connect(): void {
    const socket = new WebSocket(`ws://${location.host}/ws`);
    socket.binaryType = "arraybuffer";
    let identityFailed = false;
    socket.onopen = async () => {
      try {
        const channel = await readDaemonChannel("/api/identity");
        if (socket.readyState !== WebSocket.OPEN) return;
        this.connectedChannel = channel;
      } catch (error) {
        identityFailed = true;
        const msg = error instanceof Error ? error.message : String(error);
        this.onIdentityError(msg);
        for (const cb of this.identityErrorListeners) cb(msg);
        socket.close();
        return;
      }
      this.socket = socket;
      this.onConnection(true);
      for (const cb of this.connectionListeners) cb(true);
    };
    socket.onclose = () => {
      this.connectedChannel = undefined;
      this.socket = null;
      for (const request of this.pending.values()) {
        request.reject(new Error("connection lost"));
      }
      this.pending.clear();
      if (!identityFailed) {
        this.onConnection(false);
        for (const cb of this.connectionListeners) cb(false);
      }
      setTimeout(() => this.connect(), identityFailed ? 5000 : RECONNECT_MS);
    };
    socket.onmessage = (message) => {
      if (typeof message.data === "string") {
        this.onText(message.data);
      } else {
        this.onBinary(message.data as ArrayBuffer);
      }
    };
  }

  private onText(text: string): void {
    const message = JSON.parse(text);
    if (message.method === "workbench.add") {
      this.onWorkbenchAdd?.(message.params);
      return;
    }
    if (message.method === "session.disconnected") {
      const note = message.params as SessionDisconnectedNotification;
      this.onDisconnected(note);
      for (const cb of this.disconnectedListeners) cb(note);
      return;
    }
    // Timeline renders String(error); keep the original "Error: …" prefix.
    settleRpcResponse(this.pending, message, "Error");
  }

  private onBinary(buffer: ArrayBuffer): void {
    const view = new DataView(buffer);
    const kind = view.getUint8(0);
    if (kind === KIND_SAMPLES) {
      const batches = parseSamplesFrame(buffer);
      if (batches.length > 0) {
        this.onSamples(batches);
      }
    } else if (kind === KIND_RTT) {
      const ch = view.getUint8(4);
      const data = new Uint8Array(buffer, 9, view.getUint32(5, true));
      this.onRtt(ch, data);
      for (const cb of this.rttListeners) cb(ch, data);
    } else if (kind === KIND_BYTES && buffer.byteLength >= 32) {
      const flags = view.getUint16(2, true);
      const channel = view.getUint32(4, true);
      const byteOffset = view.getBigUint64(8, true);
      const tNs = view.getBigInt64(16, true);
      const clockEpoch = view.getUint32(24, true);
      const len = view.getUint32(28, true);
      if (32 + len <= buffer.byteLength) {
        const frame: BytesFramePayload = {
          channel,
          byteOffset,
          tNs,
          clockEpoch,
          flags,
          data: new Uint8Array(buffer, 32, len),
        };
        this.onBytes(frame);
        for (const cb of this.bytesListeners) cb(frame);
      }
    } else if (kind === KIND_EVENT) {
      let detail: unknown;
      if (buffer.byteLength >= 16) {
        const len = view.getUint16(14, true);
        if (len > 0 && buffer.byteLength >= 16 + len) {
          try {
            detail = JSON.parse(new TextDecoder().decode(new Uint8Array(buffer, 16, len)));
          } catch {
            // Ignore malformed event detail JSON
          }
        }
      }
      const ev: TimelineEvent = {
        t: Number(view.getBigInt64(4, true)),
        kind: view.getUint16(12, true),
        detail,
      };
      this.onEvent(ev);
      for (const cb of this.eventListeners) cb(ev);
    } else if (
      kind === KIND_QUERY ||
      kind === KIND_QUERY_RAW ||
      kind === KIND_QUERY_UNCHANGED ||
      kind === KIND_SPECTRUM
    ) {
      const id = view.getUint32(4, true);
      const request = this.pending.get(id);
      if (request) {
        this.pending.delete(id);
        if (kind === KIND_QUERY_UNCHANGED) {
          request.resolve(parseUnchangedQuery(view));
        } else if (kind === KIND_QUERY_RAW) {
          request.resolve(parseRawQuery(buffer, view));
        } else if (kind === KIND_SPECTRUM) {
          request.resolve(parseSpectrumFrame(buffer, view));
        } else {
          request.resolve(parseQuery(buffer, view));
        }
      }
    }
  }

  call<T>(method: string, params: object = {}): Promise<T> {
    if (!this.socket) {
      return Promise.reject(new Error("not connected"));
    }
    return sendRpcRequest<T>(this.socket, this.pending, this.nextId++, method, params);
  }
}

function parseUnchangedQuery(view: DataView): QueryResult {
  return {
    unchanged: true,
    revision: view.getUint32(8, true),
    t0: 0,
    t1: 0,
    columns: 0,
    series: new Map(),
  };
}

function parseRawQuery(buffer: ArrayBuffer, view: DataView): QueryResult {
  const count = view.getUint16(2, true);
  const points = view.getUint32(8, true);
  const revision = view.getUint32(12, true);
  const rawXs = new Float64Array(buffer, 32, points);
  const series = new Map<number, { min: Float64Array; max: Float64Array }>();
  let offset = 32 + points * 8;
  for (let index = 0; index < count; index++) {
    const id = view.getUint32(offset, true);
    const hasData = view.getUint32(offset + 4, true);
    offset += 8;
    if (hasData !== 0) {
      const vals = new Float64Array(buffer, offset, points);
      offset += points * 8;
      series.set(id, { min: vals, max: vals });
    }
  }
  return {
    raw: true,
    revision,
    t0: Number(view.getBigInt64(16, true)),
    t1: Number(view.getBigInt64(24, true)),
    columns: points,
    rawXs,
    series,
  };
}

function parseQuery(buffer: ArrayBuffer, view: DataView): QueryResult {
  const count = view.getUint16(2, true);
  const columns = view.getUint32(8, true);
  const revision = view.getUint32(12, true);
  const series = new Map<number, { min: Float64Array; max: Float64Array }>();
  let offset = 32;
  for (let index = 0; index < count; index++) {
    const id = view.getUint32(offset, true);
    offset += 8;
    const min = new Float64Array(buffer, offset, columns);
    offset += columns * 8;
    const max = new Float64Array(buffer, offset, columns);
    offset += columns * 8;
    series.set(id, { min, max });
  }
  return {
    revision,
    t0: Number(view.getBigInt64(16, true)),
    t1: Number(view.getBigInt64(24, true)),
    columns,
    series,
  };
}

/**
 * Parses a strictly 8-byte-aligned `KIND_SPECTRUM` (kind=7) binary reply.
 */
export function parseSpectrumFrame(
  buffer: ArrayBuffer,
  view: DataView = new DataView(buffer),
): SpectrumResult {
  const seriesId = view.getUint32(8, true);
  const bins = view.getUint32(12, true);
  const flags = view.getUint32(16, true);
  const nHarm = view.getUint16(20, true);
  const averages = view.getUint16(22, true);
  const dfHz = view.getFloat64(24, true);
  const fsHz = view.getFloat64(32, true);
  const f0Hz = view.getFloat64(40, true);
  const f0Amp = view.getFloat32(48, true);
  const thd = view.getFloat32(52, true);

  const harmHzOffset = 56;
  const harmAmpOffset = harmHzOffset + nHarm * 8;
  const harmOrderOffset = harmAmpOffset + nHarm * 4;
  const harmHz = nHarm > 0 ? new Float64Array(buffer, harmHzOffset, nHarm) : null;
  const harmAmp = nHarm > 0 ? new Float32Array(buffer, harmAmpOffset, nHarm) : null;
  const harmOrder = nHarm > 0 ? new Uint16Array(buffer, harmOrderOffset, nHarm) : null;
  const harmonics: SpectrumHarmonic[] = [];
  if (harmHz && harmAmp && harmOrder) {
    for (let i = 0; i < nHarm; i++) {
      harmonics.push({
        order: harmOrder[i],
        freqHz: harmHz[i],
        amplitude: harmAmp[i],
      });
    }
  }
  const rawEnd = harmOrderOffset + nHarm * 2;
  const ampOffset = (rawEnd + 7) & ~7;
  const amplitudes = new Float32Array(buffer, ampOffset, bins);
  return {
    seriesId,
    bins,
    flags,
    averages,
    dfHz,
    fsHz,
    f0Hz,
    f0Amp,
    thd,
    harmonics,
    amplitudes,
  };
}

/**
 * Parses a server-pushed `kind=1` binary sample frame.
 * Wire v2 uses an 8-byte frame header and 24-byte block headers so every typed array is 8-byte aligned.
 * Retains v1 (4 B / 20 B) fallback for compatibility.
 */
export function parseSamplesFrame(buffer: ArrayBuffer): SampleBatch[] {
  if (buffer.byteLength < 4) {
    return [];
  }
  const view = new DataView(buffer);
  if (view.getUint8(0) !== KIND_SAMPLES) {
    return [];
  }
  const ver = view.getUint8(1);
  const blocks = view.getUint16(2, true);
  const frameHdrLen = ver >= 2 ? 8 : 4;
  const blockHdrLen = ver >= 2 ? 24 : 20;
  const batches: SampleBatch[] = [];
  let offset = frameHdrLen;
  for (let b = 0; b < blocks; b++) {
    if (offset + blockHdrLen > buffer.byteLength) {
      break;
    }
    const seriesId = view.getUint32(offset, true);
    const count = view.getUint32(offset + 4, true);
    const dataAt = offset + blockHdrLen;
    const payloadBytes = count * 16;
    if (dataAt + payloadBytes > buffer.byteLength) {
      break;
    }
    const ts = new Float64Array(count);
    const valsOffset = dataAt + count * 8;
    let vs: Float64Array;
    if (ver >= 2 && (dataAt & 7) === 0) {
      const rawTs = new BigInt64Array(buffer, dataAt, count);
      for (let i = 0; i < count; i++) {
        ts[i] = Number(rawTs[i]) / 1e9;
      }
      vs = new Float64Array(buffer, valsOffset, count);
    } else {
      vs = new Float64Array(count);
      for (let i = 0; i < count; i++) {
        ts[i] = Number(view.getBigInt64(dataAt + i * 8, true)) / 1e9;
        vs[i] = view.getFloat64(valsOffset + i * 8, true);
      }
    }
    batches.push({ seriesId, ts, vs });
    offset = dataAt + payloadBytes;
  }
  return batches;
}
