/**
 * Pure Timeline context menu builder merging built-in track/signal actions with
 * plugin-contributed `contextMenuItems` from `UiExtensionRegistry`.
 */

import type { SeriesInfo } from "../client";
import { t } from "../i18n";
import type { FloatingMenuState, MenuEntry } from "../kit/ui";
import type { UiExtensionRegistry } from "./extensions/registry";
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

const SEP: MenuEntry = { kind: "sep" };
const act = (
  label: string,
  onClick: () => void,
  opts?: { shortcut?: string; disabled?: boolean },
): MenuEntry => ({ kind: "item", label, onClick, ...opts });

export function buildContextMenu(
  state: TimelineState,
  req: ContextMenuRequest,
  actions: ContextMenuActions,
  registry?: UiExtensionRegistry,
): FloatingMenuState {
  const noTime = req.timeAtCursor === null;
  const atTime = (fn: (tVal: number) => void) => () => {
    if (req.timeAtCursor !== null) fn(req.timeAtCursor);
  };
  const items: MenuEntry[] = [
    act(t("tl.ctx.zoomFit"), actions.zoomToFit, { shortcut: "Ctrl+0" }),
    act(t("tl.ctx.autoY"), () => actions.autoScaleTrackY(req.trackName), { shortcut: "Y" }),
    SEP,
    act(t("tl.ctx.placeA"), atTime(actions.placeCursorA), { shortcut: "A", disabled: noTime }),
    act(t("tl.ctx.placeB"), atTime(actions.placeCursorB), { shortcut: "B", disabled: noTime }),
    act(t("tl.ctx.pinSample"), atTime(actions.placeSampleCursor), {
      shortcut: t("tl.ctx.click"),
      disabled: noTime,
    }),
    act(t("tl.ctx.addPin"), atTime(actions.addPin), { disabled: noTime }),
  ];

  const targetPin =
    req.pinId !== undefined ? state.pins.find((p) => p.id === req.pinId) : undefined;
  if (targetPin) {
    items.push(
      act(t("tl.ctx.removePin", { label: targetPin.label }), () => actions.removePin(targetPin.id)),
    );
  }
  items.push(
    act(t("tl.ctx.clearPins"), actions.clearPins, {
      disabled: state.pins.length === 0 && state.sampleCursor === null,
    }),
    act(t("tl.ctx.clearCursors"), actions.clearCursors, {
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
    const subItems: MenuEntry[] = [
      act(t("tl.ctx.newTrack"), () => actions.moveSignalToTrack(sig, null)),
      ...(existing.length > 0 ? [SEP] : []),
      ...existing.map((tr) =>
        act(tr === cur ? `✓ ${tr}` : tr, () => actions.moveSignalToTrack(sig, tr), {
          disabled: tr === cur,
        }),
      ),
    ];
    items.push(
      SEP,
      act(t("tl.ctx.changeColor", { name: sig.name }), () => actions.changeSignalColor(sig)),
      { kind: "submenu", label: t("tl.ctx.moveToTrack", { name: sig.name }), items: subItems },
      act(
        t(state.hidden.has(sig.seriesId) ? "tl.ctx.showSignal" : "tl.ctx.hideSignal"),
        () => actions.toggleHideSignal(sig),
        { shortcut: "H" },
      ),
      act(
        t(state.soloSeriesId === sig.seriesId ? "tl.ctx.unsoloSignal" : "tl.ctx.soloSignal"),
        () => actions.toggleSoloSignal(sig),
        { shortcut: "S" },
      ),
      act(t("tl.ctx.removeSignal", { name: sig.name }), () => actions.removeSignal(sig), {
        shortcut: "Del",
      }),
    );
  }

  if (registry) {
    const ctx = { trackName: req.trackName, tSec: req.timeAtCursor, signal: sig };
    const extras = registry.getContextMenuItems(ctx);
    if (extras.length > 0) {
      items.push(SEP);
      for (const extra of extras) {
        items.push(act(extra.label(ctx), () => void extra.run(ctx), { shortcut: extra.shortcut }));
      }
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
      actions.exportVisibleCsv,
    ),
  );

  return { x: req.clientX, y: req.clientY, items };
}
