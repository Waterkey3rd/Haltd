/**
 * Pure state, bounds validation, and bounded localStorage history for the
 * built-in WebUI Approvals & Message Queue extension.
 */

import { computed, signal } from "@preact/signals";
import type { BrokerMessageEntry, BrokerStatus } from "../../protocol";

export const HISTORY_STORAGE_KEY = "haltd.approvalHistory.v1";
export const MAX_CACHED_MESSAGES = 200;

export type MessageFilter = "all" | "control" | "param" | "tool" | "denied";

export interface TuneBounds {
  minValue: number;
  maxValue: number;
  minIntervalNs: number;
  ttlNs: number;
}

export const brokerSnapshot = signal<BrokerStatus | null>(null);

export const pendingCount = computed(() => {
  const s = brokerSnapshot.value;
  if (!s) return 0;
  return (
    (s.pendingApprovals?.length ?? 0) +
    (s.pendingParams?.length ?? 0) +
    (s.pendingActions?.length ?? 0) +
    (s.pendingToolApprovals?.length ?? 0)
  );
});

export function updateBrokerSnapshot(status: BrokerStatus | null): void {
  brokerSnapshot.value = status;
}

export function parseTuneBounds(
  minRaw: string,
  maxRaw: string,
  intervalMsRaw: string,
  ttlSecRaw: string,
  requestedValue: number,
): TuneBounds | undefined {
  const values = [minRaw, maxRaw, intervalMsRaw, ttlSecRaw].map((s) => s.trim());
  if (values.some((s) => !s || !Number.isFinite(Number(s)))) return undefined;
  const [minValue, maxValue, ms, seconds] = values.map(Number);
  const minIntervalNs = ms * 1e6;
  const ttlNs = seconds * 1e9;
  if (
    minValue > requestedValue ||
    requestedValue > maxValue ||
    ![minIntervalNs, ttlNs].every((v) => Number.isSafeInteger(v) && v > 0)
  ) {
    return undefined;
  }
  return { minValue, maxValue, minIntervalNs, ttlNs };
}

export function messageKey(entry: Pick<BrokerMessageEntry, "sessionId" | "generation" | "seq">) {
  return `${entry.sessionId}:${entry.generation}:${entry.seq}`;
}

export function mergeMessages(
  existing: readonly BrokerMessageEntry[],
  incoming: readonly BrokerMessageEntry[],
  cap = MAX_CACHED_MESSAGES,
): BrokerMessageEntry[] {
  const seen = new Set<string>();
  const out: BrokerMessageEntry[] = [];
  for (const item of [...existing, ...incoming]) {
    const key = messageKey(item);
    if (seen.has(key)) continue;
    seen.add(key);
    out.push(item);
  }
  return out.length > cap ? out.slice(out.length - cap) : out;
}

export function matchesMessageFilter(entry: BrokerMessageEntry, filter: MessageFilter): boolean {
  if (filter === "all") return true;
  if (filter === "denied") {
    return (
      entry.outcome.kind === "denied" ||
      entry.outcome.kind === "busy" ||
      entry.outcome.kind === "conflict" ||
      entry.outcome.kind === "recovery_required"
    );
  }
  return entry.operation.startsWith(`${filter}.`);
}

export function loadCachedHistory(): BrokerMessageEntry[] {
  try {
    const raw = localStorage.getItem(HISTORY_STORAGE_KEY);
    if (!raw) return [];
    const parsed = JSON.parse(raw);
    if (!Array.isArray(parsed)) return [];
    return parsed
      .filter(
        (x): x is BrokerMessageEntry =>
          x &&
          typeof x === "object" &&
          typeof x.seq === "number" &&
          typeof x.sessionId === "string" &&
          typeof x.generation === "number" &&
          typeof x.operation === "string" &&
          x.outcome &&
          typeof x.outcome.kind === "string",
      )
      .slice(-MAX_CACHED_MESSAGES);
  } catch {
    return [];
  }
}

export function saveCachedHistory(entries: readonly BrokerMessageEntry[]): void {
  try {
    localStorage.setItem(HISTORY_STORAGE_KEY, JSON.stringify(entries.slice(-MAX_CACHED_MESSAGES)));
  } catch {
    // Ignore storage quota or private browsing failures.
  }
}

export function clearCachedHistory(): void {
  try {
    localStorage.removeItem(HISTORY_STORAGE_KEY);
  } catch {
    // Ignore storage failures.
  }
}

export function formatOutcomeSummary(entry: BrokerMessageEntry): string {
  const o = entry.outcome;
  if (o.kind === "denied") return `denied (${o.code ?? "?"})${o.detail ? `: ${o.detail}` : ""}`;
  if (o.kind === "param_confirmed" && o.symbol) return `${o.symbol} = ${o.value}`;
  if (o.kind === "param_granted" && o.symbol) return `granted ${o.symbol} (#${o.grantId})`;
  if (o.kind === "pending_approval") return `pending #${o.approvalId ?? "?"}`;
  if (o.detail) return `${o.kind}: ${o.detail}`;
  if (o.reason) return `${o.kind}: ${o.reason}`;
  return o.kind;
}
