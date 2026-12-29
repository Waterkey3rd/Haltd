/**
 * Single owner of the Timeline single-row top bar chrome:
 * - Mode/Source status pill (`#mode-pill-btn`) & popover (`#mode-popover`)
 * - Overflow workspace tools popover (`#more-popover`)
 * - Actionable empty-state recent Runs quick-launcher (`#empty-runs`)
 */

import { t } from "../i18n";
import type { RunEntry } from "./runHistory";
import { isExternalOrLiveDerived } from "./seriesSource";
import type { TimelineState } from "./state";
import { formatRateHz } from "./toolbar";

export interface TopChromeDeps {
  readonly state: TimelineState;
  onOpenRun(dir: string): void;
  onBackToLive(): void;
  onOpenAnalysis(dir?: string): void;
}

export interface TopChromeController {
  syncModePill(deviceLabel?: string): void;
  renderEmptyRuns(runs: readonly RunEntry[]): void;
  closeAllPopovers(): void;
  hasOpenPopover(): boolean;
}

const byId = <T extends HTMLElement>(id: string) => document.getElementById(id) as T | null;

function positionAnchoredPopover(anchor: HTMLElement, pop: HTMLElement, alignRight: boolean): void {
  const rect = anchor.getBoundingClientRect();
  pop.style.top = `${Math.round(rect.bottom + 6)}px`;
  if (alignRight) {
    pop.style.right = `${Math.max(8, Math.round(window.innerWidth - rect.right))}px`;
    pop.style.left = "auto";
  } else {
    pop.style.left = `${Math.max(8, Math.round(rect.left))}px`;
    pop.style.right = "auto";
  }
}

export function createTopChrome(deps: TopChromeDeps): TopChromeController {
  const { state } = deps;
  let lastDeviceLabel = "";

  const modeBtn = byId<HTMLButtonElement>("mode-pill-btn");
  const modePop = byId("mode-popover");
  const moreBtn = byId<HTMLButtonElement>("more-menu-btn");
  const morePop = byId("more-popover");

  function setPopoverOpen(
    btn: HTMLButtonElement | null,
    pop: HTMLElement | null,
    open: boolean,
    alignRight: boolean,
  ): void {
    if (!pop) return;
    pop.hidden = !open;
    btn?.setAttribute("aria-expanded", String(open));
    if (open && btn) {
      positionAnchoredPopover(btn, pop, alignRight);
    }
  }

  function closeAllPopovers(): void {
    setPopoverOpen(modeBtn, modePop, false, false);
    setPopoverOpen(moreBtn, morePop, false, true);
  }

  function hasOpenPopover(): boolean {
    return Boolean((modePop && !modePop.hidden) || (morePop && !morePop.hidden));
  }

  modeBtn?.addEventListener("click", (e) => {
    e.stopPropagation();
    const opening = Boolean(modePop?.hidden);
    closeAllPopovers();
    setPopoverOpen(modeBtn, modePop, opening, false);
  });
  moreBtn?.addEventListener("click", (e) => {
    e.stopPropagation();
    const opening = Boolean(morePop?.hidden);
    closeAllPopovers();
    setPopoverOpen(moreBtn, morePop, opening, true);
  });

  byId("mode-popover-close")?.addEventListener("click", () => closeAllPopovers());
  byId("more-popover-close")?.addEventListener("click", () => closeAllPopovers());

  byId("mode-replay-analyze")?.addEventListener("click", () => {
    closeAllPopovers();
    deps.onOpenAnalysis(state.offlineView?.dir);
  });
  byId("mode-replay-back")?.addEventListener("click", () => {
    closeAllPopovers();
    deps.onBackToLive();
  });

  // Auto-close More menu when clicking action buttons inside it (keep toggles/selects open).
  for (const actionId of [
    "preset-btn",
    "preview-analysis",
    "preview-bundle",
    "preview-tools",
    "timeline-plugins-btn",
    "export",
    "snapshot",
    "help-btn",
  ]) {
    byId(actionId)?.addEventListener("click", () => {
      setPopoverOpen(moreBtn, morePop, false, true);
    });
  }

  document.addEventListener("mousedown", (e) => {
    if (!hasOpenPopover()) return;
    const target = e.target as Node | null;
    if (!target) return;
    if (
      modePop?.contains(target) ||
      modeBtn?.contains(target) ||
      morePop?.contains(target) ||
      moreBtn?.contains(target)
    ) {
      return;
    }
    closeAllPopovers();
  });

  window.addEventListener("resize", () => {
    if (modePop && !modePop.hidden && modeBtn) positionAnchoredPopover(modeBtn, modePop, false);
    if (morePop && !morePop.hidden && moreBtn) positionAnchoredPopover(moreBtn, morePop, true);
  });

  function syncModePill(deviceLabel?: string): void {
    if (deviceLabel !== undefined) {
      lastDeviceLabel = deviceLabel;
    }
    const pill = byId<HTMLButtonElement>("mode-pill-btn");
    const dot = byId("mode-pill-dot");
    const textEl = byId("mode-pill-text");
    const liveControls = byId("mode-live-controls");
    const replayActions = byId("mode-replay-actions");
    const followBtn = byId<HTMLButtonElement>("follow");
    const recordBtn = byId<HTMLButtonElement>("record");
    if (!pill || !dot || !textEl) return;

    const offline = state.offlineView;
    const extCount = state.series.filter(isExternalOrLiveDerived).length;

    pill.classList.remove("is-live", "is-replay", "is-disconnected", "is-external");
    dot.classList.remove("connected", "disconnected", "replay");

    if (offline) {
      pill.classList.add("is-replay");
      dot.classList.add("replay");
      textEl.textContent = t("tl.modePill.replay", { label: offline.runId.slice(-8) });
      if (liveControls) liveControls.hidden = true;
      if (replayActions) replayActions.hidden = false;
      if (followBtn) followBtn.hidden = true;
      if (recordBtn) recordBtn.hidden = true;
      return;
    }

    if (liveControls) liveControls.hidden = false;
    if (replayActions) replayActions.hidden = true;
    if (followBtn) followBtn.hidden = false;
    if (recordBtn) recordBtn.hidden = false;

    if (state.lastConnectedTarget) {
      pill.classList.add("is-live");
      dot.classList.add("connected");
      const dev = lastDeviceLabel || "Target";
      const ratePart = state.sampleRateHz > 0 ? ` · ${formatRateHz(state.sampleRateHz)}` : "";
      textEl.textContent = `${dev}${ratePart}`;
    } else if (extCount > 0) {
      pill.classList.add("is-external");
      dot.classList.add("connected");
      textEl.textContent = t("tl.modePill.liveExternal", { count: extCount });
    } else {
      pill.classList.add("is-disconnected");
      dot.classList.add("disconnected");
      textEl.textContent = t("tl.modePill.liveDisconnected");
    }
  }

  function renderEmptyRuns(runs: readonly RunEntry[]): void {
    const container = byId("empty-runs");
    if (!container) return;
    if (runs.length === 0) {
      container.hidden = true;
      container.replaceChildren();
      return;
    }
    container.hidden = false;
    const heading = document.createElement("div");
    heading.className = "empty-section-title";
    heading.textContent = t("tl.empty.recentRuns");

    const row = document.createElement("div");
    row.className = "empty-run-chips";
    for (const run of runs.slice(0, 4)) {
      const btn = document.createElement("button");
      btn.type = "button";
      btn.className = "empty-run-chip";
      btn.title = run.dir;
      const date = run.modifiedUnixMs
        ? new Date(run.modifiedUnixMs).toLocaleTimeString([], {
            hour: "2-digit",
            minute: "2-digit",
          })
        : "";
      const idSpan = document.createElement("span");
      idSpan.className = "mono";
      idSpan.textContent = run.runId.slice(-8);
      const metaSpan = document.createElement("span");
      metaSpan.className = "empty-run-meta";
      metaSpan.textContent = date;
      btn.append(idSpan, metaSpan);
      btn.addEventListener("click", () => deps.onOpenRun(run.dir));
      row.append(btn);
    }
    container.replaceChildren(heading, row);
  }

  return {
    syncModePill,
    renderEmptyRuns,
    closeAllPopovers,
    hasOpenPopover,
  };
}
