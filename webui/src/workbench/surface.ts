/**
 * Single-Page Workbench surface routing & split-pane state (`@preact/signals`).
 *
 * Unifies `/timeline`, `/rtt`, `/info`, and registered extension surfaces (such as
 * Live Watch `/watch` or plugin panels) under a single WebSocket connection.
 */

import { signal } from "@preact/signals";

export type CoreWorkbenchSurface = "timeline" | "console" | "info";
export type WorkbenchSurface = CoreWorkbenchSurface | (string & {});
export type SplitSurface = string | null;

const SURFACE_ALIASES: Record<string, WorkbenchSurface> = {
  timeline: "timeline",
  console: "console",
  rtt: "console",
  watch: "watch",
  info: "info",
};

export function parseSurfaceToken(raw: string | null | undefined): WorkbenchSurface | null {
  const token = raw?.trim().toLowerCase();
  if (!token) return null;
  return SURFACE_ALIASES[token] ?? token;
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

export function surfaceToPath(surface: WorkbenchSurface, customPath?: string): string {
  if (customPath) return customPath;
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

export function nextSplitSurface(
  current: SplitSurface,
  splittable: readonly string[] = ["console", "watch"],
): SplitSurface {
  if (!splittable.length) return null;
  if (current === null) return splittable[0];
  const idx = splittable.indexOf(current);
  return idx >= 0 && idx + 1 < splittable.length ? splittable[idx + 1] : null;
}

export const activeSurfaceSignal = signal<WorkbenchSurface>("timeline");
export const splitSurfaceSignal = signal<SplitSurface>(null);
export const workbenchLocaleSignal = signal<number>(0);

export function syncUrlForSurface(surface: WorkbenchSurface, customPath?: string): void {
  if (typeof window === "undefined") return;
  try {
    const url = new URL(window.location.href);
    url.pathname = surfaceToPath(surface, customPath);
    url.searchParams.delete("surface");
    window.history.replaceState(null, "", url.toString());
  } catch {
    // Ignore history API restrictions in opaque origins.
  }
}
