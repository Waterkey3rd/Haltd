/**
 * Schema validator and rate/size capper for untrusted `haltd:contribute`
 * payloads arriving over `postMessage` from sandboxed plugin iframes.
 */

import type {
  AnnotationSeverity,
  PluginAnnotation,
  SandboxedContributionPayload,
  SignalDecoration,
  StatusTone,
} from "./registry";

const SAFE_COLOR_RE = /^#[0-9a-fA-F]{3,8}$/;
const str = (v: unknown, max: number) =>
  typeof v === "string" && v.trim() ? v.trim().slice(0, max) : undefined;
const fin = (v: unknown) => (typeof v === "number" && Number.isFinite(v) ? v : undefined);
const safeColor = (v: unknown) =>
  typeof v === "string" && SAFE_COLOR_RE.test(v.trim()) ? v.trim() : undefined;
const safeTone = (v: unknown): StatusTone =>
  v === "info" || v === "warn" || v === "error" || v === "ok" ? v : "neutral";
const safeSev = (v: unknown): AnnotationSeverity => (v === "warn" || v === "error" ? v : "info");

function mapArr<T>(raw: unknown, max: number, fn: (e: Record<string, unknown>) => T | null): T[] {
  if (!Array.isArray(raw)) return [];
  const out: T[] = [];
  for (const item of raw.slice(0, max)) {
    if (!item || typeof item !== "object") continue;
    const parsed = fn(item as Record<string, unknown>);
    if (parsed !== null) out.push(parsed);
  }
  return out;
}

/** Strictly validate and cap untrusted `haltd:contribute` payloads from sandboxed iframes. */
export function sanitizePluginContribution(raw: unknown): SandboxedContributionPayload {
  if (!raw || typeof raw !== "object") return {};
  const obj = raw as Record<string, unknown>;
  return {
    commands: mapArr(obj.commands, 12, (e) => {
      const id = str(e.id, 64);
      const label = str(e.label, 80);
      return id && label
        ? {
            id,
            label,
            detail: str(e.detail, 120),
            keywords: str(e.keywords, 120),
            shortcut: str(e.shortcut, 24),
            openPlugin: Boolean(e.openPlugin),
          }
        : null;
    }),
    capsuleActions: mapArr(obj.capsuleActions, 6, (e) => {
      const id = str(e.id, 64);
      const label = str(e.label, 32);
      return id && label
        ? {
            id,
            label,
            tooltip: str(e.tooltip, 120),
            primary: Boolean(e.primary),
            openPlugin: Boolean(e.openPlugin),
          }
        : null;
    }),
    contextMenuItems: mapArr(obj.contextMenuItems, 8, (e) => {
      const id = str(e.id, 64);
      const label = str(e.label, 64);
      return id && label
        ? {
            id,
            label,
            shortcut: str(e.shortcut, 24),
            requireSignal: Boolean(e.requireSignal),
            openPlugin: Boolean(e.openPlugin),
          }
        : null;
    }),
    toolbarActions: mapArr(obj.toolbarActions, 4, (e) => {
      const id = str(e.id, 64);
      const label = str(e.label, 32);
      return id && label
        ? {
            id,
            label,
            tooltip: str(e.tooltip, 120),
            slot: e.slot === "primary" ? "primary" : "more",
            active: Boolean(e.active),
            openPlugin: Boolean(e.openPlugin),
          }
        : null;
    }),
    statusItems: mapArr(obj.statusItems, 4, (e) => {
      const id = str(e.id, 64);
      const text = str(e.text, 64);
      return id && text
        ? {
            id,
            text,
            tooltip: str(e.tooltip, 140),
            tone: safeTone(e.tone),
            commandId: str(e.commandId, 64),
            openPlugin: Boolean(e.openPlugin),
          }
        : null;
    }),
    annotations: mapArr<PluginAnnotation>(obj.annotations, 64, (e) => {
      const kind = e.kind;
      if (kind !== "hline" && kind !== "vline" && kind !== "region" && kind !== "span") return null;
      const yValue = fin(e.yValue);
      const tSec = fin(e.tSec);
      const startSec = fin(e.startSec);
      const endSec = fin(e.endSec);
      if (kind === "hline" && yValue === undefined) return null;
      if (kind === "vline" && tSec === undefined) return null;
      if (
        (kind === "region" || kind === "span") &&
        (startSec === undefined || endSec === undefined)
      )
        return null;
      return {
        id: str(e.id, 64),
        kind,
        track: str(e.track, 64),
        series: str(e.series, 80),
        tSec,
        startSec,
        endSec,
        yValue,
        label: str(e.label, 48),
        color: safeColor(e.color),
        severity: safeSev(e.severity),
        dashed: Boolean(e.dashed),
      };
    }),
    signalDecorations: mapArr<SignalDecoration>(obj.signalDecorations, 32, (e) => {
      const match = str(e.match, 80);
      if (!match) return null;
      const precision = fin(e.precision);
      const tone = safeTone(e.badgeTone);
      return {
        match,
        unit: str(e.unit, 16),
        badge: str(e.badge, 16),
        badgeTone: tone === "neutral" ? undefined : tone,
        precision:
          precision !== undefined ? Math.max(0, Math.min(8, Math.round(precision))) : undefined,
      };
    }),
  };
}
