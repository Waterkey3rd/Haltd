export function parseTuneBounds(raw: string, value: number) {
  const fields = raw.split(",").map((s) => s.trim());
  if (fields.length !== 4 || fields.some((s) => !s || !Number.isFinite(Number(s)))) return;
  const [minValue, maxValue, ms, seconds] = fields.map(Number);
  const minIntervalNs = ms * 1e6,
    ttlNs = seconds * 1e9;
  if (
    minValue > value ||
    value > maxValue ||
    ![minIntervalNs, ttlNs].every((v) => Number.isSafeInteger(v) && v > 0)
  )
    return;
  return { minValue, maxValue, minIntervalNs, ttlNs };
}

/** One DAP connection. A cancel response is an acknowledgement, never a stop. */
export class PreviewStops {
  private lastStop = 0;
  private step?: number;
  private epoch = 0;
  private frames = new Map<number, number>();
  private terminal = false;
  begin(command: string, seq: number) {
    if (this.terminal) return;
    if (command === "stackTrace") {
      this.frames.set(seq, this.epoch);
      return;
    }
    if (["continue", "next", "stepIn", "stepOut", "haltd/reload", "restart"].includes(command)) {
      this.step = command === "continue" ? undefined : seq;
      this.epoch++;
    }
  }
  frameReply(request: number) {
    const epoch = this.frames.get(request);
    this.frames.delete(request);
    return !this.terminal && epoch === this.epoch;
  }
  acknowledged(request: number | undefined) {
    return !this.terminal && request !== undefined && request === this.step;
  }
  continued() {
    this.epoch++;
  }
  stop(id: number | undefined) {
    if (this.terminal || !id || id <= this.lastStop) return false;
    this.lastStop = id;
    this.epoch++;
    this.step = undefined;
    return true;
  }
  end() {
    this.terminal = true;
    this.frames.clear();
    this.step = undefined;
  }
}
