/**
 * SPA Workbench controller: synchronizes `activeSurfaceSignal` and `splitSurfaceSignal`
 * with `<body data-surface data-split>`, top-bar nav tabs, split-pane toggle, URL path,
 * and the lazy-mounted `WorkbenchSurfaces` host.
 */

import { effect } from "@preact/signals";
import type { Client } from "../client";
import { t } from "../i18n";
import {
  activeSurfaceSignal,
  isMinimalChrome,
  nextSplitSurface,
  parseSurfaceToken,
  resolveInitialSurface,
  type SplitSurface,
  splitSurfaceSignal,
  syncUrlForSurface,
  type WorkbenchSurface,
} from "./surface";
import { mountWorkbenchSurfaces } from "./WorkbenchSurfaces";

export interface WorkbenchControllerDeps {
  client: Client;
  getWorkspace: () => string | null;
  onTimelineLayoutNeeded: () => void;
  onCloseTopChrome: () => void;
  onOpenCommandPalette: () => void;
  onOpenPlugins: () => void;
  onPlotChanged: () => void;
}

export interface WorkbenchController {
  selectSurface(next: WorkbenchSurface): void;
  setSplit(next: SplitSurface): void;
}

export function initWorkbenchController(deps: WorkbenchControllerDeps): WorkbenchController {
  activeSurfaceSignal.value = resolveInitialSurface(
    window.location.pathname,
    window.location.search,
    document.body.dataset.initialSurface,
  );
  if (isMinimalChrome(window.location.search)) {
    document.body.dataset.chrome = "minimal";
  }

  function selectSurface(next: WorkbenchSurface): void {
    if (activeSurfaceSignal.peek() === next) return;
    activeSurfaceSignal.value = next;
    syncUrlForSurface(next);
    deps.onCloseTopChrome();
    if (next === "timeline") {
      deps.onTimelineLayoutNeeded();
    }
  }

  function setSplit(next: SplitSurface): void {
    splitSurfaceSignal.value = next;
    if (activeSurfaceSignal.peek() !== "timeline" && next !== null) {
      selectSurface("timeline");
    } else {
      deps.onTimelineLayoutNeeded();
    }
  }

  document.getElementById("alt-cmd-btn")?.addEventListener("click", () => {
    deps.onCloseTopChrome();
    deps.onOpenCommandPalette();
  });

  document.getElementById("split-toggle-btn")?.addEventListener("click", () => {
    setSplit(nextSplitSurface(splitSurfaceSignal.peek()));
  });

  for (const link of document.querySelectorAll<HTMLAnchorElement>("[data-surface-link]")) {
    link.addEventListener("click", (event) => {
      if (event.metaKey || event.ctrlKey || event.shiftKey || event.altKey || event.button !== 0) {
        return;
      }
      const target = parseSurfaceToken(link.dataset.surfaceLink);
      if (!target) return;
      event.preventDefault();
      selectSurface(target);
    });
  }

  effect(() => {
    const surface = activeSurfaceSignal.value;
    const split = splitSurfaceSignal.value;
    document.body.dataset.surface = surface;
    document.body.dataset.split = surface === "timeline" && split ? split : "none";
    for (const link of document.querySelectorAll<HTMLAnchorElement>("[data-surface-link]")) {
      const active = parseSurfaceToken(link.dataset.surfaceLink) === surface;
      link.classList.toggle("is-active", active);
      if (active) link.setAttribute("aria-current", "page");
      else link.removeAttribute("aria-current");
    }
    const splitBtn = document.getElementById("split-toggle-btn");
    if (splitBtn) {
      splitBtn.setAttribute("aria-pressed", String(surface === "timeline" && split !== null));
      splitBtn.title =
        split === "console"
          ? t("wb.split.console")
          : split === "watch"
            ? t("wb.split.watch")
            : t("wb.split.title");
    }
  });

  mountWorkbenchSurfaces(document.getElementById("workbench-alt-surfaces"), {
    client: deps.client,
    getWorkspace: deps.getWorkspace,
    onSelectSurface: selectSurface,
    onSetSplit: setSplit,
    onOpenPlugins: deps.onOpenPlugins,
    onPlotChanged: deps.onPlotChanged,
  });

  return { selectSurface, setSplit };
}
