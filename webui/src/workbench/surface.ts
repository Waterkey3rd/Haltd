/**
 * Single-Page Workbench surface routing & split-pane state (`@preact/signals`).
 *
 * Unifies `/timeline`, `/rtt`, `/watch`, `/info`, and `?surface=...` under a single
 * WebSocket connection so switching views or docking a split pane never reloads
 * the page or drops `StreamBuffer`, `offlineView`, or cursors.
 */

import { signal } from "@preact/signals";

export type WorkbenchSurface = "timeline" | "console" | "watch" | "info";
export type SplitSurface = null | "console" | "watch";

const SURFACE_ALIASES: Record<string, WorkbenchSurface> = {
  timeline: "timeline",
  console: "console",
  rtt: "console",
  watch: "watch",
  info: "info",
};

export function parseSurfaceToken(raw: string | null | undefined): WorkbenchSurface | null {
  if (!raw) return null;
  return SURFACE_ALIASES[raw.trim().toLowerCase()] ?? null;
}

export function resolveInitialSurface(
  pathname: string,
  search: string,
  bodyInitialSurface?: string | null,
): WorkbenchSurface {
  const qs = new URLSearchParams(search);
  const fromQuery = parseSurfaceToken(qs.get("surface"));
  if (fromQuery) return fromQuery;

  const fromBody = parseSurfaceToken(bodyInitialSurface);
  if (fromBody) return fromBody;

  const clean = pathname.replace(/\/+$/, "").toLowerCase();
  if (clean === "/rtt" || clean.endsWith("/rtt.html")) return "console";
  if (clean === "/watch" || clean.endsWith("/watch.html")) return "watch";
  if (clean === "/info" || clean.endsWith("/info.html")) return "info";
  return "timeline";
}

export function surfaceToPath(surface: WorkbenchSurface): string {
  switch (surface) {
    case "console":
      return "/rtt";
    case "watch":
      return "/watch";
    case "info":
      return "/info";
    default:
      return "/timeline";
  }
}

export function isMinimalChrome(search: string): boolean {
  return new URLSearchParams(search).get("chrome") === "minimal";
}

export function nextSplitSurface(current: SplitSurface): SplitSurface {
  if (current === null) return "console";
  if (current === "console") return "watch";
  return null;
}

export const activeSurfaceSignal = signal<WorkbenchSurface>("timeline");
export const splitSurfaceSignal = signal<SplitSurface>(null);
export const workbenchLocaleSignal = signal<number>(0);

export function syncUrlForSurface(surface: WorkbenchSurface): void {
  if (typeof window === "undefined") return;
  try {
    const url = new URL(window.location.href);
    url.pathname = surfaceToPath(surface);
    url.searchParams.delete("surface");
    window.history.replaceState(null, "", url.toString());
  } catch {
    // Ignore history API restrictions in opaque origins.
  }
}
