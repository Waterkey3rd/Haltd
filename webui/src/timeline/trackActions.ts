/**
 * Unified Timeline track/signal actions, context menu builder, and keyboard
 * shortcut dispatcher operating directly on `TimelineStore`.
 */

import type { SeriesInfo } from "../client";
import { t } from "../i18n";
import type { FloatingMenuState, MenuEntry } from "../kit/ui";
import type { InteractionCallbacks } from "./interactions";
import { isInputElement, resolveShortcut } from "./keymap";
import { FOLLOW_LAG_S, fitTimeRange, spanSeconds, stepDivision } from "./math";
import { draftSignals, editDraft, statusMessage } from "./planDraft";
import { isServerSeries, seriesKind } from "./seriesSource";
import {
  addPin,
  clearAllPins,
  effectiveGroupOf,
  getGroupYScale,
  nextCustomTrackName,
  nowSeconds,
  removePin,
  setSeriesList,
  type TrackRow,
} from "./state";
import type { TimelineStore } from "./store";
import { stopFollowing } from "./toolbar";
import { applyTrackYScale, redrawTrackOverlaysOnly, repaintTracksAppearance } from "./tracks";

export interface ContextMenuRequest {
  clientX: number;
  clientY: number;
  trackName: string;
  timeAtCursor: number | null;
  pinId?: number;
  signal?: SeriesInfo;
}

const SEP: MenuEntry = { kind: "sep" };
const act = (
  label: string,
  onClick: () => void,
  opts?: { shortcut?: string; disabled?: boolean },
): MenuEntry => ({ kind: "item", label, onClick, ...opts });

export class TrackActions {
  constructor(private readonly store: TimelineStore) {}

  private get state() {
    return this.store.state;
  }

  private invalidateCursors = () =>
    this.store.queryCtrl.scheduler.invalidate("readouts", "inspector", "overlays");

  setDragging = (active: boolean) => {
    this.store.dragging.value = active;
  };

  selectTrack = (trackName: string) => {
    const { state } = this;
    state.selectedTrack = trackName;
    const track = state.tracks.find((tr) => tr.name === trackName);
    if (
      track &&
      (state.selectedSeriesId === null ||
        !track.members.some((m) => m.seriesId === state.selectedSeriesId))
    ) {
      state.selectedSeriesId = track.members[0]?.seriesId ?? null;
    }
    this.store.bumpUi();
  };

  selectSignal = (item: SeriesInfo, trackName: string) => {
    this.state.selectedSeriesId = item.seriesId;
    this.state.selectedTrack = trackName;
    this.store.bumpUi();
  };

  zoomToRange = (tA: number, tB: number) => {
    const fitted = fitTimeRange(tA, tB);
    stopFollowing(this.state);
    this.state.division = fitted.division;
    this.state.viewEnd = fitted.viewEnd;
    this.store.bumpUi();
    this.store.queryCtrl.requestRefresh();
  };

  fitAllHistory = () => {
    if (this.state.offlineView) {
      return this.zoomToRange(0, Math.max(0.01, this.state.offlineView.durationSec));
    }
    const now = Math.max(nowSeconds(this.state) - FOLLOW_LAG_S, this.state.viewEnd, 0.5);
    const lo = Math.max(0, this.state.historyStart);
    this.zoomToRange(lo, Math.max(lo + 0.01, now));
  };

  clearCursors = () => {
    Object.assign(this.state, {
      cursorA: null,
      cursorB: null,
      sampleCursor: null,
      sampleCursorPinned: false,
    });
    this.invalidateCursors();
  };

  autoScaleTrackY = (trackName: string) => {
    const track = this.state.tracks.find((tr) => tr.name === trackName);
    if (!track) return;
    getGroupYScale(this.state, trackName).auto = true;
    track.autoYCache = null;
    this.store.bumpUi();
    if (this.state.lastColumns) this.store.queryCtrl.scheduler.invalidate("waveforms");
    else this.store.queryCtrl.requestRefresh();
  };

  toggleAutoY = (trackName: string) => {
    const track = this.state.tracks.find((tr) => tr.name === trackName);
    if (!track) return;
    const cfg = getGroupYScale(this.state, trackName);
    if (cfg.auto) {
      Object.assign(cfg, {
        auto: false,
        min: track.plot.scales.y.min ?? -1,
        max: track.plot.scales.y.max ?? 1,
      });
    } else {
      cfg.auto = true;
      track.autoYCache = null;
    }
    this.store.bumpUi();
    if (
      this.state.lastColumns ||
      track.members.some((m) => this.state.streamBuffer.hasTrace(m.seriesId))
    ) {
      this.store.queryCtrl.scheduler.invalidate("waveforms");
    }
  };

  setManualYRange = (trackName: string, min: number, max: number) => {
    const track = this.state.tracks.find((tr) => tr.name === trackName);
    if (!track) return;
    Object.assign(getGroupYScale(this.state, trackName), { auto: false, min, max });
    applyTrackYScale(this.state, track);
    this.store.bumpUi();
  };

  toggleCollapse = (trackName: string) => {
    const cfg = getGroupYScale(this.state, trackName);
    cfg.collapsed = !cfg.collapsed;
    this.store.rebuild();
  };

  async applySeriesColor(item: SeriesInfo, color: string): Promise<void> {
    item.color = color;
    if (isServerSeries(item)) {
      await this.store.client
        .call("timeline.update", {
          seriesId: item.seriesId,
          color,
          ...(item.group ? { group: item.group } : {}),
        })
        .catch(() => {});
    }
    repaintTracksAppearance(this.state);
    this.store.bumpUi();
  }

  async moveSeriesToTrack(seriesId: number, targetTrack: string | null): Promise<void> {
    const item = this.state.series.find((s) => s.seriesId === seriesId);
    if (!item) return;
    const nextGroup = targetTrack ?? nextCustomTrackName(this.state, item.name);
    item.group = nextGroup;
    this.state.splitLanes = false;
    this.state.selectedTrack = nextGroup;
    if (seriesId >= 0) {
      await this.store.client
        .call("timeline.update", {
          seriesId,
          group: nextGroup,
          ...(item.color ? { color: item.color } : {}),
        })
        .catch(() => {});
    }
    this.store.rebuild();
  }

  async plotRttSignalToTrack(signalName: string, targetTrack: string | null): Promise<void> {
    const group = targetTrack ?? nextCustomTrackName(this.state, `rtt:${signalName}`);
    await this.store.client.call("rtt.plot", { rttSignal: signalName, group });
    this.state.selectedTrack = group;
    await this.store.queryCtrl.loadSeries();
  }

  removeRttSeries(seriesId: number): void {
    void this.store.client
      .call("rtt.unplot", { seriesId })
      .then(() => this.store.queryCtrl.loadSeries())
      .catch((err) => statusMessage(String(err)));
  }

  toggleSignalHide = (item: SeriesInfo) => {
    this.state.soloSeriesId = null;
    if (this.state.hidden.has(item.seriesId)) this.state.hidden.delete(item.seriesId);
    else this.state.hidden.add(item.seriesId);
    repaintTracksAppearance(this.state);
    this.store.bumpUi();
  };

  toggleSignalSolo = (item: SeriesInfo) => {
    this.state.soloSeriesId = this.state.soloSeriesId === item.seriesId ? null : item.seriesId;
    repaintTracksAppearance(this.state);
    this.store.bumpUi();
  };

  async removeSignal(item: SeriesInfo): Promise<void> {
    const { state } = this;
    if (state.soloSeriesId === item.seriesId) state.soloSeriesId = null;
    if (state.selectedSeriesId === item.seriesId) state.selectedSeriesId = null;
    const kind = seriesKind(item);
    if (kind === "offline-derived") {
      setSeriesList(
        state,
        state.series.filter((s) => s.seriesId !== item.seriesId),
      );
      if (state.derivedOverlay) {
        state.derivedOverlay = {
          ...state.derivedOverlay,
          offlineSeriesIds: state.derivedOverlay.offlineSeriesIds.filter(
            (id) => id !== item.seriesId,
          ),
        };
      }
      state.streamBuffer.retainSeries(state.series.map((s) => s.seriesId));
      this.store.rebuild();
      return this.store.queryCtrl.requestRefresh();
    }
    try {
      if (kind === "external" || kind === "live-derived") {
        await this.store.client.call("source.unregister", { seriesId: item.seriesId });
      } else if (item.actualMode === "rtt") {
        await this.store.client.call("rtt.unplot", { seriesId: item.seriesId });
      } else {
        await editDraft(
          this.store.client,
          state,
          draftSignals(state).filter((s) => s.expr !== item.name),
        );
      }
    } catch (error) {
      return statusMessage(String(error));
    }
    await this.store.queryCtrl.loadSeries();
  }

  pickColorForSignal = (item: SeriesInfo) => {
    const picker = Object.assign(document.createElement("input"), { type: "color" });
    Object.assign(picker.style, { position: "fixed", opacity: "0", pointerEvents: "none" });
    document.body.append(picker);
    picker.onchange = () => {
      void this.applySeriesColor(item, picker.value);
      picker.remove();
    };
    picker.onblur = () => picker.remove();
    picker.click();
  };

  openContextMenu = (req: ContextMenuRequest) => {
    const { state } = this;
    const noTime = req.timeAtCursor === null;
    const atTime = (fn: (tVal: number) => void) => () => {
      if (req.timeAtCursor !== null) fn(req.timeAtCursor);
    };
    const items: MenuEntry[] = [
      act(t("tl.ctx.zoomFit"), this.fitAllHistory, { shortcut: "Ctrl+0" }),
      act(t("tl.ctx.autoY"), () => this.autoScaleTrackY(req.trackName), { shortcut: "Y" }),
      SEP,
      act(
        t("tl.ctx.placeA"),
        atTime((v) => {
          state.cursorA = v;
          this.invalidateCursors();
        }),
        { shortcut: "A", disabled: noTime },
      ),
      act(
        t("tl.ctx.placeB"),
        atTime((v) => {
          state.cursorB = v;
          this.invalidateCursors();
        }),
        { shortcut: "B", disabled: noTime },
      ),
      act(
        t("tl.ctx.pinSample"),
        atTime((v) => {
          state.sampleCursor = v;
          state.sampleCursorPinned = true;
          this.invalidateCursors();
        }),
        { shortcut: t("tl.ctx.click"), disabled: noTime },
      ),
      act(
        t("tl.ctx.addPin"),
        atTime((v) => {
          addPin(state, v);
          this.invalidateCursors();
        }),
        { disabled: noTime },
      ),
    ];
    const pin = req.pinId !== undefined ? state.pins.find((p) => p.id === req.pinId) : undefined;
    if (pin) {
      items.push(
        act(t("tl.ctx.removePin", { label: pin.label }), () => {
          if (removePin(state, pin.id)) this.invalidateCursors();
        }),
      );
    }
    items.push(
      act(
        t("tl.ctx.clearPins"),
        () => {
          clearAllPins(state);
          this.invalidateCursors();
        },
        { disabled: state.pins.length === 0 && state.sampleCursor === null },
      ),
      act(t("tl.ctx.clearCursors"), this.clearCursors, {
        shortcut: "Esc",
        disabled: state.cursorA === null && state.cursorB === null && state.sampleCursor === null,
      }),
    );

    const trackSigs = state.series.filter((s) => effectiveGroupOf(state, s) === req.trackName);
    const sig =
      req.signal ?? trackSigs.find((s) => s.seriesId === state.selectedSeriesId) ?? trackSigs[0];
    if (sig) {
      const existing = [...new Set(state.series.map((s) => effectiveGroupOf(state, s)))];
      const cur = effectiveGroupOf(state, sig);
      items.push(
        SEP,
        act(t("tl.ctx.changeColor", { name: sig.name }), () => this.pickColorForSignal(sig)),
        {
          kind: "submenu",
          label: t("tl.ctx.moveToTrack", { name: sig.name }),
          items: [
            act(t("tl.ctx.newTrack"), () => void this.moveSeriesToTrack(sig.seriesId, null)),
            ...(existing.length > 0 ? [SEP] : []),
            ...existing.map((tr) =>
              act(
                tr === cur ? `✓ ${tr}` : tr,
                () => void this.moveSeriesToTrack(sig.seriesId, tr),
                { disabled: tr === cur },
              ),
            ),
          ],
        },
        act(
          t(state.hidden.has(sig.seriesId) ? "tl.ctx.showSignal" : "tl.ctx.hideSignal"),
          () => this.toggleSignalHide(sig),
          { shortcut: "H" },
        ),
        act(
          t(state.soloSeriesId === sig.seriesId ? "tl.ctx.unsoloSignal" : "tl.ctx.soloSignal"),
          () => this.toggleSignalSolo(sig),
          { shortcut: "S" },
        ),
        act(t("tl.ctx.removeSignal", { name: sig.name }), () => void this.removeSignal(sig), {
          shortcut: "Del",
        }),
      );
    }

    const ctx = { trackName: req.trackName, tSec: req.timeAtCursor, signal: sig };
    const extras = this.store.registry.getContextMenuItems(ctx);
    if (extras.length > 0) {
      items.push(SEP);
      for (const extra of extras) {
        items.push(act(extra.label(ctx), () => void extra.run(ctx), { shortcut: extra.shortcut }));
      }
    }
    items.push(
      SEP,
      act(
        t(
          state.cursorA !== null && state.cursorB !== null
            ? "tl.ctx.exportCursorsCsv"
            : "tl.ctx.exportCsv",
        ),
        () => this.store.openPopover("export"),
      ),
    );
    this.store.contextMenu.value = { x: req.clientX, y: req.clientY, items } as FloatingMenuState;
  };

  openSignalContextMenu = (event: MouseEvent, trackName: string, signal: SeriesInfo) =>
    this.openContextMenu({
      clientX: event.clientX,
      clientY: event.clientY,
      trackName,
      timeAtCursor: this.state.hoverTime ?? this.state.sampleCursor,
      signal,
    });

  readonly interactionCallbacks: InteractionCallbacks = {
    onSelectTrack: this.selectTrack,
    onStopFollowing: () => stopFollowing(this.state, () => this.store.bumpUi()),
    onRefresh: () => {
      this.store.bumpUi();
      this.store.queryCtrl.requestRefresh();
    },
    onRedrawOverlays: () => this.store.queryCtrl.scheduler.invalidate("overlays"),
    onHoverImmediate: () => redrawTrackOverlaysOnly(this.state),
    onUpdateReadouts: () => this.store.queryCtrl.scheduler.invalidate("readouts"),
    onUpdateMeasure: () => this.store.queryCtrl.scheduler.invalidate("inspector"),
    onApplyTrackY: (track: TrackRow) => {
      applyTrackYScale(this.state, track);
      this.store.bumpUi();
    },
    onFocusSpan: (start, end) => {
      this.state.cursorA = start;
      this.state.cursorB = end;
      const pad = Math.max(0.002, (end - start) * 0.2);
      this.zoomToRange(start - pad, end + pad);
      this.store.queryCtrl.scheduler.invalidate("inspector", "overlays");
    },
    onZoomToRange: this.zoomToRange,
    onSelectRange: (t0, t1, trackName, instantZoom) => {
      this.state.cursorA = Math.min(t0, t1);
      this.state.cursorB = Math.max(t0, t1);
      this.selectTrack(trackName);
      if (instantZoom) this.zoomToRange(this.state.cursorA, this.state.cursorB);
      this.invalidateCursors();
      this.store.revealCapsule(trackName);
    },
    onPlaceSampleCursor: (time) => {
      this.state.sampleCursor = time;
      this.state.sampleCursorPinned = true;
      this.invalidateCursors();
    },
    onContextMenu: this.openContextMenu,
  };

  wireShortcuts(): () => void {
    const { store, state } = this;
    const panTo = (nextEnd: number) => {
      stopFollowing(state, () => store.bumpUi());
      state.viewEnd = nextEnd;
      store.queryCtrl.requestRefresh();
    };
    const stepZoom = (dir: -1 | 1) => {
      state.division = stepDivision(state.division, dir);
      store.bumpUi();
      store.queryCtrl.requestRefresh();
    };
    const onKeyDown = (event: KeyboardEvent) => {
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
      const sig =
        state.series.find((s) => s.seriesId === state.selectedSeriesId) ??
        state.tracks.find((tr) => tr.name === state.selectedTrack)?.members[0];
      switch (action) {
        case "toggleFollow":
          return store.toggleFollow();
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
          store.bumpUi();
          store.queryCtrl.requestRefresh();
          return store.queryCtrl.scheduler.wake();
        case "zoomIn":
          return stepZoom(-1);
        case "zoomOut":
          return stepZoom(1);
        case "fitAll":
          return this.fitAllHistory();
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
          store.bumpUi();
          return next.element.scrollIntoView({ block: "nearest" });
        }
        case "deleteSelectedSignal":
          return sig ? void this.removeSignal(sig) : undefined;
        case "placeCursorA":
        case "placeCursorB":
          if (state.hoverTime === null) return;
          if (action === "placeCursorA") state.cursorA = state.hoverTime;
          else state.cursorB = state.hoverTime;
          return this.invalidateCursors();
        case "clearCursors":
          return store.closeTopOverlays() ? undefined : this.clearCursors();
        case "toggleHideSignal":
          return sig ? this.toggleSignalHide(sig) : undefined;
        case "toggleSoloSignal":
          return sig ? this.toggleSignalSolo(sig) : undefined;
        case "autoScaleTrackY": {
          const name = state.selectedTrack ?? (sig ? effectiveGroupOf(state, sig) : null);
          return name ? this.autoScaleTrackY(name) : undefined;
        }
        case "focusExpr":
          return store.focusExprInput();
        case "openCommandPalette":
          return store.openCommandPalette();
        case "toggleHelp":
          store.helpOpen.value = !store.helpOpen.peek();
          return;
      }
    };
    window.addEventListener("keydown", onKeyDown);
    return () => window.removeEventListener("keydown", onKeyDown);
  }
}
