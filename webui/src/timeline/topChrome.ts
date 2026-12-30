/** Single owner of the Timeline top bar chrome: mode pill, overflow popover, and recent runs. */

import { t } from "../i18n";
import type { RunEntry } from "../protocol";
import { byId, el } from "./dom";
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

function positionPopover(anchor: HTMLElement, pop: HTMLElement, alignRight: boolean): void {
  const rect = anchor.getBoundingClientRect();
  Object.assign(pop.style, {
    top: `${Math.round(rect.bottom + 6)}px`,
    left: alignRight ? "auto" : `${Math.max(8, Math.round(rect.left))}px`,
    right: alignRight ? `${Math.max(8, Math.round(window.innerWidth - rect.right))}px` : "auto",
  });
}

const MORE_CLOSE_IDS = [
  "preset-btn",
  "preview-analysis",
  "preview-bundle",
  "preview-tools",
  "timeline-plugins-btn",
  "export",
  "snapshot",
  "help-btn",
];

export function createTopChrome(deps: TopChromeDeps): TopChromeController {
  const { state } = deps;
  let lastDeviceLabel = "";

  const modeBtn = byId<HTMLButtonElement>("mode-pill-btn");
  const modePop = byId("mode-popover");
  const moreBtn = byId<HTMLButtonElement>("more-menu-btn");
  const morePop = byId("more-popover");

  const setOpen = (
    btn: HTMLButtonElement | null,
    pop: HTMLElement | null,
    open: boolean,
    alignRight: boolean,
  ) => {
    if (!pop) return;
    pop.hidden = !open;
    btn?.setAttribute("aria-expanded", String(open));
    if (open && btn) positionPopover(btn, pop, alignRight);
  };

  const closeAllPopovers = () => {
    setOpen(modeBtn, modePop, false, false);
    setOpen(moreBtn, morePop, false, true);
  };
  const hasOpenPopover = () =>
    Boolean((modePop && !modePop.hidden) || (morePop && !morePop.hidden));

  const toggle =
    (btn: HTMLButtonElement | null, pop: HTMLElement | null, right: boolean) => (e: Event) => {
      e.stopPropagation();
      const opening = Boolean(pop?.hidden);
      closeAllPopovers();
      setOpen(btn, pop, opening, right);
    };
  modeBtn?.addEventListener("click", toggle(modeBtn, modePop, false));
  moreBtn?.addEventListener("click", toggle(moreBtn, morePop, true));
  byId("mode-popover-close")?.addEventListener("click", closeAllPopovers);
  byId("more-popover-close")?.addEventListener("click", closeAllPopovers);

  byId("mode-replay-analyze")?.addEventListener("click", () => {
    closeAllPopovers();
    deps.onOpenAnalysis(state.offlineView?.dir);
  });
  byId("mode-replay-back")?.addEventListener("click", () => {
    closeAllPopovers();
    deps.onBackToLive();
  });
  for (const id of MORE_CLOSE_IDS) {
    byId(id)?.addEventListener("click", () => setOpen(moreBtn, morePop, false, true));
  }

  document.addEventListener("mousedown", (e) => {
    const target = e.target as Node | null;
    if (
      !hasOpenPopover() ||
      !target ||
      [modePop, modeBtn, morePop, moreBtn].some((n) => n?.contains(target))
    ) {
      return;
    }
    closeAllPopovers();
  });
  window.addEventListener("resize", () => {
    if (modePop && !modePop.hidden && modeBtn) positionPopover(modeBtn, modePop, false);
    if (morePop && !morePop.hidden && moreBtn) positionPopover(moreBtn, morePop, true);
  });

  function syncModePill(deviceLabel?: string): void {
    if (deviceLabel !== undefined) lastDeviceLabel = deviceLabel;
    const pill = byId<HTMLButtonElement>("mode-pill-btn");
    const dot = byId("mode-pill-dot");
    const textEl = byId("mode-pill-text");
    if (!pill || !dot || !textEl) return;

    const offline = state.offlineView;
    const extCount = state.series.filter(isExternalOrLiveDerived).length;
    pill.classList.remove("is-live", "is-replay", "is-disconnected", "is-external");
    dot.classList.remove("connected", "disconnected", "replay");

    const isReplay = Boolean(offline);
    for (const [id, hide] of [
      ["mode-live-controls", isReplay],
      ["mode-replay-actions", !isReplay],
      ["follow", isReplay],
      ["record", isReplay],
    ] as const) {
      const node = byId(id);
      if (node) node.hidden = hide;
    }

    if (offline) {
      pill.classList.add("is-replay");
      dot.classList.add("replay");
      textEl.textContent = t("tl.modePill.replay", { label: offline.runId.slice(-8) });
    } else if (state.lastConnectedTarget) {
      pill.classList.add("is-live");
      dot.classList.add("connected");
      const ratePart = state.sampleRateHz > 0 ? ` · ${formatRateHz(state.sampleRateHz)}` : "";
      textEl.textContent = `${lastDeviceLabel || "Target"}${ratePart}`;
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
    container.hidden = runs.length === 0;
    if (runs.length === 0) {
      container.replaceChildren();
      return;
    }
    container.replaceChildren(
      el("div", { cls: "empty-section-title", text: t("tl.empty.recentRuns") }),
      el(
        "div",
        { cls: "empty-run-chips" },
        ...runs.slice(0, 4).map((run) => {
          const date = run.modifiedUnixMs
            ? new Date(run.modifiedUnixMs).toLocaleTimeString([], {
                hour: "2-digit",
                minute: "2-digit",
              })
            : "";
          return el(
            "button",
            {
              type: "button",
              cls: "empty-run-chip",
              title: run.dir,
              onclick: () => deps.onOpenRun(run.dir),
            },
            el("span", { cls: "mono", text: run.runId.slice(-8) }),
            el("span", { cls: "empty-run-meta", text: date }),
          );
        }),
      ),
    );
  }

  return { syncModePill, renderEmptyRuns, closeAllPopovers, hasOpenPopover };
}
