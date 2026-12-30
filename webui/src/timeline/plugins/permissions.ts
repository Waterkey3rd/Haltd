/**
 * Host-side read-only RPC policy for sandboxed plugin UI iframes.
 *
 * Mirrors `HOST_UI_ALLOWED_RPCS` in the Rust daemon so both the iframe bridge
 * and `/api/rpc` independently enforce `host_allowlist ∩ manifest.ui.allowedRpcs`.
 */

export const READ_ONLY_UI_RPCS = new Set([
  "timeline.list",
  "timeline.query",
  "analysis.spectrum",
  "source.list",
  "source.derivedOverlays",
]);

export function isPluginRpcAllowed(method: string, allowedRpcs: readonly string[]): boolean {
  return READ_ONLY_UI_RPCS.has(method) && allowedRpcs.includes(method);
}

export type PluginUiSlot = "dialog" | "drawer" | "panel";

export interface PluginUiEntry {
  id: string;
  title: string;
  uiUrl: string;
  slot: PluginUiSlot;
  allowedRpcs: string[];
  extensionUrl?: string | null;
  styleUrls?: readonly string[];
  trustDigest?: string;
}
