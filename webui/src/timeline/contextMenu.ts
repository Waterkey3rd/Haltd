import { h, render } from "preact";
import type { SeriesInfo } from "../client";
import { t } from "../i18n";
import { FloatingMenu, type MenuEntry } from "../kit/ui";
import { effectiveGroupOf, type TimelineState } from "./state";

export interface ContextMenuActions {
  zoomToFit: () => void;
  autoScaleTrackY: (trackName: string) => void;
  placeCursorA: (time: number) => void;
  placeCursorB: (time: number) => void;
  placeSampleCursor: (time: number) => void;
  addPin: (time: number) => void;
  removePin: (id: number) => void;
  clearPins: () => void;
  clearCursors: () => void;
  changeSignalColor: (item: SeriesInfo) => void;
  moveSignalToTrack: (item: SeriesInfo, targetTrack: string | null) => void;
  toggleHideSignal: (item: SeriesInfo) => void;
  toggleSoloSignal: (item: SeriesInfo) => void;
  removeSignal: (item: SeriesInfo) => void;
  exportVisibleCsv: () => void;
}

export interface ContextMenuRequest {
  clientX: number;
  clientY: number;
  trackName: string;
  timeAtCursor: number | null;
  pinId?: number;
  signal?: SeriesInfo;
}

let menuHost: HTMLDivElement | null = null;

function ensureMenuHost(): HTMLDivElement {
  if (!menuHost) {
    menuHost = document.createElement("div");
    document.body.append(menuHost);
  }
  return menuHost;
}

export function hideContextMenu(): void {
  if (menuHost) render(null, menuHost);
}

export function showContextMenu(
  state: TimelineState,
  req: ContextMenuRequest,
  actions: ContextMenuActions,
): void {
  const items: MenuEntry[] = [
    { kind: "item", label: t("tl.ctx.zoomFit"), shortcut: "Ctrl+0", onClick: actions.zoomToFit },
    {
      kind: "item",
      label: t("tl.ctx.autoY"),
      shortcut: "Y",
      onClick: () => actions.autoScaleTrackY(req.trackName),
    },
    { kind: "sep" },
    {
      kind: "item",
      label: t("tl.ctx.placeA"),
      shortcut: "A",
      disabled: req.timeAtCursor === null,
      onClick: () => {
        if (req.timeAtCursor !== null) actions.placeCursorA(req.timeAtCursor);
      },
    },
    {
      kind: "item",
      label: t("tl.ctx.placeB"),
      shortcut: "B",
      disabled: req.timeAtCursor === null,
      onClick: () => {
        if (req.timeAtCursor !== null) actions.placeCursorB(req.timeAtCursor);
      },
    },
    {
      kind: "item",
      label: t("tl.ctx.pinSample"),
      shortcut: t("tl.ctx.click"),
      disabled: req.timeAtCursor === null,
      onClick: () => {
        if (req.timeAtCursor !== null) actions.placeSampleCursor(req.timeAtCursor);
      },
    },
    {
      kind: "item",
      label: t("tl.ctx.addPin"),
      disabled: req.timeAtCursor === null,
      onClick: () => {
        if (req.timeAtCursor !== null) actions.addPin(req.timeAtCursor);
      },
    },
  ];

  if (req.pinId !== undefined) {
    const targetPin = state.pins.find((p) => p.id === req.pinId);
    if (targetPin) {
      items.push({
        kind: "item",
        label: t("tl.ctx.removePin", { label: targetPin.label }),
        onClick: () => actions.removePin(targetPin.id),
      });
    }
  }

  items.push(
    {
      kind: "item",
      label: t("tl.ctx.clearPins"),
      disabled: state.pins.length === 0 && state.sampleCursor === null,
      onClick: actions.clearPins,
    },
    {
      kind: "item",
      label: t("tl.ctx.clearCursors"),
      shortcut: "Esc",
      disabled: state.cursorA === null && state.cursorB === null && state.sampleCursor === null,
      onClick: actions.clearCursors,
    },
  );

  const trackSignals = state.series.filter((s) => effectiveGroupOf(state, s) === req.trackName);
  const targetSignal =
    req.signal ??
    trackSignals.find((s) => s.seriesId === state.selectedSeriesId) ??
    trackSignals[0];

  if (targetSignal) {
    const existingTracks = [...new Set(state.series.map((s) => effectiveGroupOf(state, s)))];
    const currentTrack = effectiveGroupOf(state, targetSignal);
    const subItems: MenuEntry[] = [
      {
        kind: "item",
        label: t("tl.ctx.newTrack"),
        onClick: () => actions.moveSignalToTrack(targetSignal, null),
      },
    ];
    if (existingTracks.length > 0) subItems.push({ kind: "sep" });
    for (const track of existingTracks) {
      subItems.push({
        kind: "item",
        label: track === currentTrack ? `✓ ${track}` : track,
        disabled: track === currentTrack,
        onClick: () => actions.moveSignalToTrack(targetSignal, track),
      });
    }
    items.push(
      { kind: "sep" },
      {
        kind: "item",
        label: t("tl.ctx.changeColor", { name: targetSignal.name }),
        onClick: () => actions.changeSignalColor(targetSignal),
      },
      {
        kind: "submenu",
        label: t("tl.ctx.moveToTrack", { name: targetSignal.name }),
        items: subItems,
      },
      {
        kind: "item",
        label: t(
          state.hidden.has(targetSignal.seriesId) ? "tl.ctx.showSignal" : "tl.ctx.hideSignal",
        ),
        shortcut: "H",
        onClick: () => actions.toggleHideSignal(targetSignal),
      },
      {
        kind: "item",
        label: t(
          state.soloSeriesId === targetSignal.seriesId
            ? "tl.ctx.unsoloSignal"
            : "tl.ctx.soloSignal",
        ),
        shortcut: "S",
        onClick: () => actions.toggleSoloSignal(targetSignal),
      },
      {
        kind: "item",
        label: t("tl.ctx.removeSignal", { name: targetSignal.name }),
        shortcut: "Del",
        onClick: () => actions.removeSignal(targetSignal),
      },
    );
  }

  items.push(
    { kind: "sep" },
    {
      kind: "item",
      label:
        state.cursorA !== null && state.cursorB !== null
          ? t("tl.ctx.exportCursorsCsv")
          : t("tl.ctx.exportCsv"),
      onClick: actions.exportVisibleCsv,
    },
  );

  render(
    h(FloatingMenu, {
      menu: { x: req.clientX, y: req.clientY, items },
      onClose: hideContextMenu,
    }),
    ensureMenuHost(),
  );
}

/** Retained for compatibility; FloatingMenu manages its own outside-click/Escape/resize dismiss. */
export function initContextMenuDismiss(): void {}
