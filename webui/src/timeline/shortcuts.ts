import type { SeriesInfo } from "../client";
import { byId } from "./dom";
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
  const panTo = (nextEnd: number) => {
    stopFollowing(state);
    state.viewEnd = nextEnd;
    syncFollowButton(state);
    deps.requestRefresh();
  };
  const stepZoom = (dir: -1 | 1) => {
    state.division = stepDivision(state.division, dir);
    syncDivisionControls(state);
    deps.requestRefresh();
  };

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
    if (action === "blurInput") return (event.target as HTMLElement | null)?.blur();
    if (action !== "toggleHelp" && action !== "clearCursors") event.preventDefault();

    const selectedSignal =
      state.series.find((s) => s.seriesId === state.selectedSeriesId) ??
      state.tracks.find((tr) => tr.name === state.selectedTrack)?.members[0];

    switch (action) {
      case "toggleFollow":
        return byId("follow")?.click();
      case "panLeftDiv":
        return panTo(state.viewEnd - state.division);
      case "panRightDiv":
        return panTo(Math.min(nowSeconds(state), state.viewEnd + state.division));
      case "panLeftScreen":
        return panTo(state.viewEnd - spanSeconds(state.division));
      case "panRightScreen":
        return panTo(Math.min(nowSeconds(state), state.viewEnd + spanSeconds(state.division)));
      case "jumpStart":
        return panTo(Math.max(0, state.historyStart) + spanSeconds(state.division));
      case "jumpEnd":
        state.followLive = true;
        state.clockPll.reset();
        state.viewEnd = nowSeconds(state) - FOLLOW_LAG_S;
        syncFollowButton(state);
        deps.requestRefresh();
        return scheduler.wake();
      case "zoomIn":
        return stepZoom(-1);
      case "zoomOut":
        return stepZoom(1);
      case "fitAll":
        return deps.fitAllHistory();
      case "selectPrevTrack":
      case "selectNextTrack": {
        if (state.tracks.length === 0) return;
        const cur = state.tracks.findIndex((tr) => tr.name === state.selectedTrack);
        const idx =
          cur < 0
            ? 0
            : Math.max(
                0,
                Math.min(state.tracks.length - 1, cur + (action === "selectPrevTrack" ? -1 : 1)),
              );
        const next = state.tracks[idx];
        state.selectedTrack = next.name;
        state.selectedSeriesId = next.members[0]?.seriesId ?? null;
        updateTrackSelectionHighlight(state);
        return next.element.scrollIntoView({ block: "nearest" });
      }
      case "deleteSelectedSignal":
        return selectedSignal ? void deps.removeSignal(selectedSignal) : undefined;
      case "placeCursorA":
      case "placeCursorB":
        if (state.hoverTime === null) return;
        if (action === "placeCursorA") state.cursorA = state.hoverTime;
        else state.cursorB = state.hoverTime;
        return scheduler.invalidate("readouts", "inspector", "overlays");
      case "clearCursors": {
        if (deps.closeTopChrome()) return;
        const help = byId("help-modal");
        const events = byId("events-popover");
        if (help && !help.hidden) help.hidden = true;
        else if (byId("preset-popover") && !byId("preset-popover")?.hidden)
          deps.closePresetPopover();
        else if (byId("export-popover") && !byId("export-popover")?.hidden)
          deps.closeExportPopover();
        else if (events && !events.hidden) events.hidden = true;
        else deps.clearCursors();
        return;
      }
      case "toggleHideSignal":
        return selectedSignal ? deps.toggleSignalHide(selectedSignal) : undefined;
      case "toggleSoloSignal":
        return selectedSignal ? deps.toggleSignalSolo(selectedSignal) : undefined;
      case "autoScaleTrackY": {
        const name =
          state.selectedTrack ?? (selectedSignal ? effectiveGroupOf(state, selectedSignal) : null);
        return name ? deps.autoScaleTrackY(name) : undefined;
      }
      case "focusExpr":
        return byId<HTMLInputElement>("expr")?.focus();
      case "openCommandPalette":
        return deps.openCommandPalette();
      case "toggleHelp": {
        const help = byId("help-modal");
        if (help) help.hidden = !help.hidden;
      }
    }
  });
}
