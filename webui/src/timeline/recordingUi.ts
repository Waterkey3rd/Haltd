import type { Client, TimelineEvent } from "../client";
import { t } from "../i18n";
import type { OperatorResult } from "./analysis/model";
import { type RunEntry, showHistory } from "./runHistory";
import type { TimelineState } from "./state";

export interface SessionBannerOpts {
  variant: "warn" | "playback";
  badge: string;
  text: string;
  primaryLabel?: string;
  onPrimary?: () => void;
  secondaryLabel?: string;
  onSecondary?: () => void;
}

export interface RecordingUiDeps {
  readonly client: Client;
  readonly state: TimelineState;
  applyEvent(event: TimelineEvent): void;
  loadSeries(): Promise<void>;
  fitAllHistory(): void;
  resetStreamRenderEnd(): void;
  setMeasureText(text: string): void;
  openExportPopover(): void;
  onMountDerived?(result: OperatorResult): void;
}

export interface RecordingUiController {
  wsRpcParam(): Record<string, string>;
  syncSourceDropdown(): void;
  refreshRecordingsList(): Promise<void>;
  showSessionBanner(opts: SessionBannerOpts): void;
  hideSessionBanner(): void;
  openRecordingSource(target: string): Promise<void>;
}

export function formatDurationClock(secs: number): string {
  const total = Math.max(0, Math.round(secs));
  const mm = String(Math.floor(total / 60)).padStart(2, "0");
  const ss = String(total % 60).padStart(2, "0");
  return `${mm}:${ss}`;
}

export function createRecordingUi(deps: RecordingUiDeps): RecordingUiController {
  const { client, state } = deps;
  let runs: RunEntry[] = [];
  const analysis = document.getElementById("preview-analysis");
  analysis?.addEventListener("click", async () => {
    const { showAnalysis } = await import("./analysis/Panel");
    showAnalysis(client, runs, runs[0]?.dir, deps.onMountDerived);
  });
  const toolsBtn = document.getElementById("preview-tools");
  toolsBtn?.addEventListener("click", async () => {
    const { showControlledTool } = await import("./tools/Panel");
    showControlledTool(client);
  });
  const bundleBtn = document.getElementById("preview-bundle");
  bundleBtn?.addEventListener("click", async () => {
    const { showBundleCompat } = await import("./bundle/Panel");
    showBundleCompat(client, runs, runs[0]?.dir);
  });

  function wsRpcParam(): Record<string, string> {
    return state.workspace ? { workspace: state.workspace } : {};
  }

  function syncSourceDropdown(): void {
    const select = document.getElementById("recording-source") as HTMLSelectElement | null;
    if (analysis) analysis.hidden = false;
    if (bundleBtn) bundleBtn.hidden = false;
    if (toolsBtn) toolsBtn.hidden = false;
    if (!select) return;
    const liveGroup = document.createElement("optgroup");
    liveGroup.label = t("tl.source.groupLive");
    liveGroup.append(new Option(t("tl.source.live"), "live"));

    const children: HTMLElement[] = [liveGroup];
    for (const run of runs) {
      const date = run.modifiedUnixMs ? new Date(run.modifiedUnixMs).toLocaleString() : "";
      const option = new Option(`${date} · ${run.runId.slice(-8)}`, run.dir);
      option.title = run.dir;
      children.push(option);
    }
    select.replaceChildren(...children);
    select.value = "live";
  }

  async function refreshRecordingsList(): Promise<void> {
    try {
      runs = (await client.call<{ runs: RunEntry[] }>("run.list", wsRpcParam())).runs;
      syncSourceDropdown();
      return;
    } catch {
      // Ignore when backend is not connected yet
    }
  }

  function showSessionBanner(opts: SessionBannerOpts): void {
    const banner = document.getElementById("session-banner");
    const badge = document.getElementById("session-banner-badge");
    const text = document.getElementById("session-banner-text");
    const pri = document.getElementById("session-banner-primary") as HTMLButtonElement | null;
    const sec = document.getElementById("session-banner-secondary") as HTMLButtonElement | null;
    if (!banner || !badge || !text) return;
    banner.classList.remove("is-warn", "is-playback");
    banner.classList.add(opts.variant === "warn" ? "is-warn" : "is-playback");
    badge.textContent = opts.badge;
    text.textContent = opts.text;
    if (pri) {
      if (opts.primaryLabel && opts.onPrimary) {
        pri.textContent = opts.primaryLabel;
        pri.hidden = false;
        pri.onclick = opts.onPrimary;
      } else {
        pri.hidden = true;
        pri.onclick = null;
      }
    }
    if (sec) {
      if (opts.secondaryLabel && opts.onSecondary) {
        sec.textContent = opts.secondaryLabel;
        sec.hidden = false;
        sec.onclick = opts.onSecondary;
      } else {
        sec.hidden = true;
        sec.onclick = null;
      }
    }
    banner.hidden = false;
  }

  function hideSessionBanner(): void {
    const banner = document.getElementById("session-banner");
    if (banner) banner.hidden = true;
  }

  async function openRecordingSource(target: string): Promise<void> {
    try {
      if (target !== "live") await showHistory(client, target, runs, deps.onMountDerived);
    } catch (error) {
      deps.setMeasureText(String(error));
    } finally {
      syncSourceDropdown();
    }
  }

  return {
    wsRpcParam,
    syncSourceDropdown,
    refreshRecordingsList,
    showSessionBanner,
    hideSessionBanner,
    openRecordingSource,
  };
}
