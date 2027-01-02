/**
 * Host Bridge Contract v1 — minimal cross-IDE postMessage protocol shared by
 * VS Code, JetBrains JCEF, Zed/Neovim companion windows, and standalone browsers.
 *
 * When running in a standalone browser (`window.parent === window`), every host
 * hook degrades gracefully with zero external dependencies.
 */

export type HostActionName =
  | "openConfigureWizard"
  | "openProbeWizard"
  | "openDevicePicker"
  | "openYaml"
  | "openServeLog"
  | "copyDiagnostics"
  | "buildAndReload"
  | "fetchSvd"
  | "viewMemory"
  | "toggleWatchpoint"
  | "popOutLiveWatch"
  | "dockLiveWatch"
  | "addToLiveWatch"
  | "addToTimeline";

export type HostInboundMessage =
  | { type: "haltd:refresh" }
  | { type: "haltd:set-workspace"; workspace: string }
  | { type: "haltd:info-view"; view: "overview" | "memmap" }
  | { type: "haltd:watch-add"; expr: string; reveal?: boolean }
  | { type: "haltd:watch-focus" }
  | { type: "haltd:watch-frame"; frameId?: number; threadId?: number }
  | { type: "haltd:watch-columns"; columns: string[] };

let pickSeq = 1;

export function isEmbeddedInIdeHost(): boolean {
  return typeof window !== "undefined" && window.parent !== null && window.parent !== window;
}

export function notifyHostBridgeReady(): void {
  if (!isEmbeddedInIdeHost()) return;
  window.parent.postMessage({ type: "haltd:bridge-ready" }, "*");
}

export function openSourceInHost(file: string, line?: number, col?: number): boolean {
  if (!isEmbeddedInIdeHost()) return false;
  window.parent.postMessage(
    {
      type: "haltd:open-source",
      file,
      ...(line !== undefined ? { line } : {}),
      ...(col !== undefined ? { col } : {}),
    },
    "*",
  );
  return true;
}

export function runHostAction(action: HostActionName, payload?: Record<string, unknown>): boolean {
  if (!isEmbeddedInIdeHost()) return false;
  window.parent.postMessage({ type: "haltd:host-action", action, ...(payload ?? {}) }, "*");
  return true;
}

export function pickPathInHost(
  kind: "elf" | "dir" | "manifest",
  timeoutMs = 120_000,
): Promise<string | null> {
  if (!isEmbeddedInIdeHost()) return Promise.resolve(null);
  const requestId = `pick_${Date.now()}_${pickSeq++}`;
  return new Promise<string | null>((resolve) => {
    const timer = window.setTimeout(() => {
      window.removeEventListener("message", onMsg);
      resolve(null);
    }, timeoutMs);
    const onMsg = (event: MessageEvent<unknown>) => {
      const msg = event.data as { type?: string; requestId?: string; path?: string | null } | null;
      if (msg?.type !== "haltd:pick-path-result" || msg.requestId !== requestId) return;
      window.clearTimeout(timer);
      window.removeEventListener("message", onMsg);
      resolve(typeof msg.path === "string" && msg.path.trim() ? msg.path : null);
    };
    window.addEventListener("message", onMsg);
    window.parent.postMessage({ type: "haltd:pick-path", requestId, kind }, "*");
  });
}

export function subscribeHostCommands(listener: (msg: HostInboundMessage) => void): () => void {
  if (typeof window === "undefined") return () => {};
  const handler = (event: MessageEvent<unknown>) => {
    const msg = event.data as HostInboundMessage | null;
    if (!msg || typeof msg !== "object" || typeof msg.type !== "string") return;
    if (
      msg.type === "haltd:refresh" ||
      msg.type === "haltd:set-workspace" ||
      msg.type === "haltd:info-view" ||
      msg.type === "haltd:watch-add" ||
      msg.type === "haltd:watch-focus" ||
      msg.type === "haltd:watch-frame" ||
      msg.type === "haltd:watch-columns"
    ) {
      listener(msg);
    }
  };
  window.addEventListener("message", handler);
  return () => window.removeEventListener("message", handler);
}
