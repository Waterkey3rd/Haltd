import { detectLogLevel, type LogLevel, stripAnsi } from "./filters";

export interface LogLine {
  id: number;
  raw: string;
  plain: string;
  level: LogLevel;
  tsMs: number;
}

export const DEFAULT_MAX_LINES = 50_000;
const DEDUP_WINDOW = 64;

/**
 * Per-channel bounded line ring buffer that survives channel switching and
 * deduplicates overlapping daemon backlog replays on WebSocket reconnect.
 */
export class LineRing {
  private lines: LogLine[] = [];
  private partial = "";
  private nextOffset?: bigint;
  private nextId = 1;
  private unread = 0;
  private decoder = new TextDecoder("utf-8", { fatal: false });
  private pendingReconnectDedup = false;

  constructor(readonly maxLines = DEFAULT_MAX_LINES) {}

  get length(): number {
    return this.lines.length + (this.partial.length > 0 ? 1 : 0);
  }

  get unreadCount(): number {
    return this.unread;
  }

  markRead(): void {
    this.unread = 0;
  }

  beginChunk(offset: bigint, length: number, reset: boolean): void {
    if (reset || (this.nextOffset !== undefined && this.nextOffset !== offset)) {
      this.decoder.decode();
      this.partial = "";
      this.pendingReconnectDedup = false;
    }
    this.nextOffset = offset + BigInt(length);
  }

  markReconnectPending(): void {
    this.decoder.decode();
    this.partial = "";
    this.nextOffset = undefined;
    this.pendingReconnectDedup = this.lines.length > 0;
  }

  clear(): void {
    this.decoder.decode();
    this.nextOffset = undefined;
    this.lines = [];
    this.partial = "";
    this.unread = 0;
    this.pendingReconnectDedup = false;
  }

  snapshot(): LogLine[] {
    if (!this.partial) return this.lines;
    const plain = stripAnsi(this.partial);
    return [
      ...this.lines,
      {
        id: this.nextId,
        raw: this.partial,
        plain,
        level: detectLogLevel(plain),
        tsMs: Date.now(),
      },
    ];
  }

  exportPlainText(includeTimestamp = false): string {
    const all = this.snapshot();
    return all
      .map((line) => (includeTimestamp ? `${formatHostTs(line.tsMs)} ${line.plain}` : line.plain))
      .join("\n");
  }

  appendBytes(bytes: Uint8Array, activeChannel: boolean, nowMs = Date.now()): number {
    if (bytes.length === 0) return 0;
    const text = this.decoder.decode(bytes, { stream: true });
    return this.appendText(text, activeChannel, nowMs);
  }

  appendText(chunk: string, activeChannel: boolean, nowMs = Date.now()): number {
    if (!chunk) return 0;
    const normalized = chunk.replace(/\r\n/g, "\n").replace(/\r/g, "\n");
    const combined = this.partial + normalized;
    const parts = combined.split("\n");
    const trailing = parts.pop() ?? "";

    let incoming = parts;
    if (this.pendingReconnectDedup && incoming.length > 0) {
      this.pendingReconnectDedup = false;
      const overlap = findTailOverlap(this.lines, incoming);
      if (overlap > 0) {
        incoming = incoming.slice(overlap);
      }
    }

    let added = 0;
    for (const raw of incoming) {
      const plain = stripAnsi(raw);
      this.lines.push({
        id: this.nextId++,
        raw,
        plain,
        level: detectLogLevel(plain),
        tsMs: nowMs,
      });
      added++;
    }

    if (this.lines.length > this.maxLines) {
      this.lines.splice(0, this.lines.length - this.maxLines);
    }
    this.partial = trailing;

    if (!activeChannel) {
      this.unread += added;
    }
    return added;
  }
}

/**
 * Find the longest suffix of `existing` that matches a prefix of `incoming`
 * (within the last DEDUP_WINDOW lines) so reconnect backlog replay does not duplicate lines.
 */
function findTailOverlap(existing: LogLine[], incoming: string[]): number {
  const maxCheck = Math.min(existing.length, incoming.length, DEDUP_WINDOW);
  for (let len = maxCheck; len >= 1; len--) {
    let matches = true;
    const start = existing.length - len;
    for (let i = 0; i < len; i++) {
      if (existing[start + i].raw !== incoming[i]) {
        matches = false;
        break;
      }
    }
    if (matches) return len;
  }
  return 0;
}

export function formatHostTs(ms: number): string {
  const d = new Date(ms);
  const hh = String(d.getHours()).padStart(2, "0");
  const mm = String(d.getMinutes()).padStart(2, "0");
  const ss = String(d.getSeconds()).padStart(2, "0");
  const mmm = String(d.getMilliseconds()).padStart(3, "0");
  return `${hh}:${mm}:${ss}.${mmm}`;
}
