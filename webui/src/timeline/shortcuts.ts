import type { SeriesInfo } from "../client";
import { isInputElement, resolveShortcut } from "./keymap";
import { FOLLOW_LAG_S, spanSeconds, stepDivision } from "./math";
import type { RenderScheduler } from "./scheduler";
import { effectiveGroupOf, nowSeconds, type TimelineState } from "./state";
import { stopFollowing, syncDivisionControls, syncFollowButton } from "./toolbar";
import { updateTrackSelectionHighlight } from "./tracks";

export interface ShortcutDeps {
  readonly state: TimelineState;
  readonly scheduler: RenderScheduler;
  requestRefresh(): void;
  fitAllHistory(): void;
  clearCursors(): void;
  removeSignal(item: SeriesInfo): Promise<void>;
  toggleSignalHide(item: SeriesInfo): void;
  toggleSignalSolo(item: SeriesInfo): void;
  autoScaleTrackY(trackName: string): void;
  closePresetPopover(): void;
  closeExportPopover(): void;
  openCommandPalette(): void;
  closeTopChrome(): boolean;
}

export function wireKeyboardShortcuts(deps: ShortcutDeps): void {
  const { state, scheduler } = deps;

  window.addEventListener("keydown", (event) => {
    if (event.target instanceof Element && event.target.closest("dialog.run-analysis")) return;
    const action = resolveShortcut({
      key: event.key,
      ctrlKey: event.ctrlKey,
      metaKey: event.metaKey,
      shiftKey: event.shiftKey,
      altKey: event.altKey,
      isInputFocused: isInputElement(event.target),
    });
    if (!action) return;
    if (action === "blurInput") {
      (event.target as HTMLElement | null)?.blur();
      return;
    }

    if (action !== "toggleHelp" && action !== "clearCursors") {
      event.preventDefault();
    }

    const selectedSignal =
      state.series.find((s) => s.seriesId === state.selectedSeriesId) ??
      state.tracks.find((t) => t.name === state.selectedTrack)?.members[0];

    switch (action) {
      case "toggleFollow":
        document.getElementById("follow")?.click();
        break;
      case "panLeftDiv":
        stopFollowing(state);
        state.viewEnd -= state.division;
        syncFollowButton(state);
        deps.requestRefresh();
        break;
      case "panRightDiv":
        stopFollowing(state);
        state.viewEnd = Math.min(nowSeconds(state), state.viewEnd + state.division);
        syncFollowButton(state);
        deps.requestRefresh();
        break;
      case "panLeftScreen":
        stopFollowing(state);
        state.viewEnd -= spanSeconds(state.division);
        syncFollowButton(state);
        deps.requestRefresh();
        break;
      case "panRightScreen":
        stopFollowing(state);
        state.viewEnd = Math.min(nowSeconds(state), state.viewEnd + spanSeconds(state.division));
        syncFollowButton(state);
        deps.requestRefresh();
        break;
      case "jumpStart":
        stopFollowing(state);
        state.viewEnd = Math.max(0, state.historyStart) + spanSeconds(state.division);
        syncFollowButton(state);
        deps.requestRefresh();
        break;
      case "jumpEnd":
        state.followLive = true;
        state.clockPll.reset();
        state.viewEnd = nowSeconds(state) - FOLLOW_LAG_S;
        syncFollowButton(state);
        deps.requestRefresh();
        scheduler.wake();
        break;
      case "zoomIn":
        state.division = stepDivision(state.division, -1);
        syncDivisionControls(state);
        deps.requestRefresh();
        break;
      case "zoomOut":
        state.division = stepDivision(state.division, 1);
        syncDivisionControls(state);
        deps.requestRefresh();
        break;
      case "fitAll":
        deps.fitAllHistory();
        break;
      case "selectPrevTrack":
      case "selectNextTrack": {
        if (state.tracks.length === 0) break;
        const curIdx = state.tracks.findIndex((t) => t.name === state.selectedTrack);
        const delta = action === "selectPrevTrack" ? -1 : 1;
        const nextIdx =
          curIdx < 0 ? 0 : Math.max(0, Math.min(state.tracks.length - 1, curIdx + delta));
        const nextTrack = state.tracks[nextIdx];
        state.selectedTrack = nextTrack.name;
        state.selectedSeriesId = nextTrack.members[0]?.seriesId ?? null;
        updateTrackSelectionHighlight(state);
        nextTrack.element.scrollIntoView({ block: "nearest" });
        break;
      }
      case "deleteSelectedSignal":
        if (selectedSignal) void deps.removeSignal(selectedSignal);
        break;
      case "placeCursorA":
        if (state.hoverTime !== null) {
          state.cursorA = state.hoverTime;
          scheduler.invalidate("readouts", "inspector", "overlays");
        }
        break;
      case "placeCursorB":
        if (state.hoverTime !== null) {
          state.cursorB = state.hoverTime;
          scheduler.invalidate("readouts", "inspector", "overlays");
        }
        break;
      case "clearCursors": {
        if (deps.closeTopChrome()) break;
        const help = document.getElementById("help-modal");
        const events = document.getElementById("events-popover");
        const presetPop = document.getElementById("preset-popover");
        const exportPop = document.getElementById("export-popover");
        if (help && !help.hidden) {
          help.hidden = true;
        } else if (presetPop && !presetPop.hidden) {
          deps.closePresetPopover();
        } else if (exportPop && !exportPop.hidden) {
          deps.closeExportPopover();
        } else if (events && !events.hidden) {
          events.hidden = true;
        } else {
          deps.clearCursors();
        }
        break;
      }
      case "toggleHideSignal":
        if (selectedSignal) deps.toggleSignalHide(selectedSignal);
        break;
      case "toggleSoloSignal":
        if (selectedSignal) deps.toggleSignalSolo(selectedSignal);
        break;
      case "autoScaleTrackY": {
        const trackName =
          state.selectedTrack ?? (selectedSignal ? effectiveGroupOf(state, selectedSignal) : null);
        if (trackName) deps.autoScaleTrackY(trackName);
        break;
      }
      case "focusExpr":
        (document.getElementById("expr") as HTMLInputElement | null)?.focus();
        break;
      case "openCommandPalette":
        deps.openCommandPalette();
        break;
      case "toggleHelp": {
        const help = document.getElementById("help-modal");
        if (help) help.hidden = !help.hidden;
        break;
      }
    }
  });
}
