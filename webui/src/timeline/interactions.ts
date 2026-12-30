import type { SeriesInfo } from "../client";
import {
  FOLLOW_LAG_S,
  panYRange,
  pxToTime,
  spanSeconds,
  WHEEL_STEP,
  zoomDivisionAround,
} from "./math";
import { spanAt } from "./spanRenderer";
import {
  getGroupYScale,
  getTrackOverRect,
  nowSeconds,
  type Pin,
  type TimelineState,
  type TrackRow,
} from "./state";
import type { ContextMenuRequest } from "./trackActions";

export interface InteractionCallbacks {
  onSelectTrack: (trackName: string) => void;
  onStopFollowing: () => void;
  onRefresh: () => void;
  onRedrawOverlays: () => void;
  onHoverImmediate: () => void;
  onUpdateReadouts: () => void;
  onUpdateMeasure: () => void;
  onApplyTrackY: (track: TrackRow) => void;
  onFocusSpan: (t0: number, t1: number) => void;
  onZoomToRange: (t0: number, t1: number) => void;
  onSelectRange?: (t0: number, t1: number, trackName: string, instantZoom: boolean) => void;
  onPlaceSampleCursor: (time: number) => void;
  onContextMenu: (req: ContextMenuRequest) => void;
}

type DragState =
  | {
      mode: "pan-xy";
      button: number;
      x: number;
      y: number;
      end: number;
      yMin: number;
      yMax: number;
      panX: boolean;
      panY: boolean;
    }
  | { mode: "pan-y"; y: number; yMin: number; yMax: number }
  | { mode: "box"; x0: number }
  | { mode: "cursor-s" }
  | { mode: "cursor-a" }
  | { mode: "cursor-b" }
  | { mode: "pin"; id: number };

export function attachTrackInteractions(
  state: TimelineState,
  track: TrackRow,
  callbacks: InteractionCallbacks,
): AbortController {
  const ac = new AbortController();
  const { signal } = ac;
  const { plot, name: groupName } = track;
  const over = plot.over;

  let drag: DragState | null = null;
  let wheelTravel = 0;
  let currentCursor = "default";
  const setCursor = (next: string) => {
    if (currentCursor !== next) {
      currentCursor = next;
      over.style.cursor = next;
    }
  };
  const clampRelX = (clientX: number, rect: DOMRect) =>
    Math.max(0, Math.min(rect.width, clientX - rect.left));
  const hitSpan = (event: MouseEvent, rect: DOMRect) =>
    spanAt(
      state.derivedOverlay?.spans,
      event.clientX - rect.left,
      event.clientY - rect.top,
      rect.width,
      (t) => plot.valToPos(t, "x", false),
    );
  const isNearCursor = (clientX: number, rectLeft: number, val: number | null) =>
    val !== null && Math.abs(clientX - rectLeft - plot.valToPos(val, "x", false)) <= 6;
  const findNearPin = (clientX: number, rectLeft: number): Pin | undefined => {
    for (let i = state.pins.length - 1; i >= 0; i--) {
      if (isNearCursor(clientX, rectLeft, state.pins[i].t)) return state.pins[i];
    }
    return undefined;
  };
  const applyYPan = (dy: number, yMin: number, yMax: number, rectH: number) => {
    const next = panYRange(yMin, yMax, dy, over.clientHeight || rectH);
    Object.assign(getGroupYScale(state, groupName), { auto: false, min: next.min, max: next.max });
    callbacks.onApplyTrackY(track);
  };
  const startPanXY = (e: MouseEvent, button: number, yMin: number, yMax: number) => {
    drag = {
      mode: "pan-xy",
      button,
      x: e.clientX,
      y: e.clientY,
      end: state.followLive ? nowSeconds(state) - FOLLOW_LAG_S : state.viewEnd,
      yMin,
      yMax,
      panX: false,
      panY: false,
    };
    setCursor("grabbing");
  };

  over.addEventListener(
    "wheel",
    (event) => {
      event.preventDefault();
      const rect = over.getBoundingClientRect();
      if (event.shiftKey) {
        const rawDelta =
          Math.abs(event.deltaX) > Math.abs(event.deltaY) ? event.deltaX : event.deltaY;
        if (rawDelta === 0) return;
        const yCfg = getGroupYScale(state, groupName);
        const curMin = yCfg.auto ? (plot.scales.y.min ?? -1) : yCfg.min;
        const curMax = yCfg.auto ? (plot.scales.y.max ?? 1) : yCfg.max;
        const span = curMax - curMin || 1;
        const fracY =
          1 - Math.max(0, Math.min(1, (event.clientY - rect.top) / Math.max(1, rect.height)));
        const pivotY = curMin + span * fracY;
        const newSpan = span * (rawDelta > 0 ? 1.2 : 1 / 1.2);
        Object.assign(yCfg, {
          auto: false,
          min: pivotY - newSpan * fracY,
          max: pivotY + newSpan * (1 - fracY),
        });
        return callbacks.onApplyTrackY(track);
      }
      if (event.ctrlKey || event.metaKey) {
        wheelTravel += event.deltaY;
        if (Math.abs(wheelTravel) < WHEEL_STEP) return;
        const steps = Math.sign(wheelTravel);
        wheelTravel = 0;
        const frac = (event.clientX - rect.left) / Math.max(1, rect.width);
        const curEnd = state.followLive ? nowSeconds(state) - FOLLOW_LAG_S : state.viewEnd;
        const zoomed = zoomDivisionAround(state.division, curEnd, steps, frac);
        callbacks.onStopFollowing();
        state.division = zoomed.division;
        state.viewEnd = zoomed.viewEnd;
        return callbacks.onRefresh();
      }
      const rawDelta =
        Math.abs(event.deltaX) > Math.abs(event.deltaY) ? event.deltaX : event.deltaY;
      if (rawDelta === 0) return;
      callbacks.onStopFollowing();
      state.viewEnd = Math.min(
        nowSeconds(state),
        state.viewEnd + (rawDelta / 400) * spanSeconds(state.division),
      );
      callbacks.onRefresh();
    },
    { passive: false, signal },
  );

  over.addEventListener(
    "mousedown",
    (event) => {
      callbacks.onSelectTrack(groupName);
      const yCfg = getGroupYScale(state, groupName);
      const yMin = yCfg.auto ? (plot.scales.y.min ?? -1) : yCfg.min;
      const yMax = yCfg.auto ? (plot.scales.y.max ?? 1) : yCfg.max;
      if (event.button === 1) {
        event.preventDefault();
        return startPanXY(event, 1, yMin, yMax);
      }
      if (event.button !== 0) return;
      const rect = over.getBoundingClientRect();
      if (event.ctrlKey || event.metaKey) {
        const x0 = (event.clientX - rect.left) * (devicePixelRatio || 1) + plot.bbox.left;
        drag = { mode: "box", x0 };
        state.boxSelect = { groupName, x0, x1: x0 };
        return;
      }
      if (event.shiftKey) {
        drag = { mode: "pan-y", y: event.clientY, yMin, yMax };
        return setCursor("ns-resize");
      }
      if (isNearCursor(event.clientX, rect.left, state.cursorB)) {
        drag = { mode: "cursor-b" };
        return;
      }
      if (isNearCursor(event.clientX, rect.left, state.cursorA)) {
        drag = { mode: "cursor-a" };
        return;
      }
      if (isNearCursor(event.clientX, rect.left, state.sampleCursor)) {
        drag = { mode: "cursor-s" };
        return;
      }
      const hitPin = findNearPin(event.clientX, rect.left);
      if (hitPin) {
        drag = { mode: "pin", id: hitPin.id };
        return;
      }
      const span = hitSpan(event, rect);
      if (span) return callbacks.onFocusSpan(span.startSec, span.endSec);
      startPanXY(event, 0, yMin, yMax);
    },
    { signal },
  );

  over.addEventListener("auxclick", (e) => e.button === 1 && e.preventDefault(), { signal });

  over.addEventListener(
    "mousemove",
    (event) => {
      const rect = getTrackOverRect(track);
      const relX = clampRelX(event.clientX, rect);
      state.hoverRelX = relX;
      state.hoverTrack = groupName;
      state.hoverTime = plot.posToVal(relX, "x");
      callbacks.onUpdateReadouts();
      if (drag) return;
      const span = hitSpan(event, rect);
      const title = span
        ? [span.severity.toUpperCase(), span.label, span.detail].filter(Boolean).join(" · ")
        : "";
      if (over.title !== title) over.title = title;
      const near =
        isNearCursor(event.clientX, rect.left, state.cursorA) ||
        isNearCursor(event.clientX, rect.left, state.cursorB) ||
        isNearCursor(event.clientX, rect.left, state.sampleCursor) ||
        findNearPin(event.clientX, rect.left) !== undefined;
      setCursor(
        near
          ? "ew-resize"
          : event.ctrlKey || event.metaKey
            ? "crosshair"
            : span
              ? "pointer"
              : "default",
      );
      callbacks.onHoverImmediate();
    },
    { signal },
  );

  over.addEventListener(
    "mouseleave",
    () => {
      if (over.title) over.title = "";
      if (!drag) {
        state.hoverRelX = state.hoverTrack = state.hoverTime = null;
        callbacks.onUpdateReadouts();
        callbacks.onRedrawOverlays();
      }
    },
    { signal },
  );

  over.addEventListener(
    "dblclick",
    (e) =>
      callbacks.onPlaceSampleCursor(
        plot.posToVal(clampRelX(e.clientX, over.getBoundingClientRect()), "x"),
      ),
    { signal },
  );

  over.addEventListener(
    "contextmenu",
    (event) => {
      event.preventDefault();
      const rect = over.getBoundingClientRect();
      const relX = clampRelX(event.clientX, rect);
      const min = plot.scales.x.min ?? 0;
      const max = plot.scales.x.max ?? 0;
      const signalMatch: SeriesInfo | undefined =
        track.members.find((m) => m.seriesId === state.selectedSeriesId) ?? track.members[0];
      callbacks.onContextMenu({
        clientX: event.clientX,
        clientY: event.clientY,
        trackName: groupName,
        timeAtCursor: max > min ? pxToTime(relX, rect.width, min, max) : plot.posToVal(relX, "x"),
        pinId: findNearPin(event.clientX, rect.left)?.id,
        signal: signalMatch,
      });
    },
    { signal },
  );

  window.addEventListener(
    "mousemove",
    (event) => {
      if (!drag) return;
      const rect = getTrackOverRect(track);
      const relX = clampRelX(event.clientX, rect);
      if (
        drag.mode === "cursor-s" ||
        drag.mode === "cursor-a" ||
        drag.mode === "cursor-b" ||
        drag.mode === "pin"
      ) {
        const tVal = plot.posToVal(relX, "x");
        if (drag.mode === "cursor-s") {
          state.sampleCursor = tVal;
          callbacks.onUpdateReadouts();
        } else if (drag.mode === "cursor-a") state.cursorA = tVal;
        else if (drag.mode === "cursor-b") state.cursorB = tVal;
        else {
          const pinId = drag.id;
          const pin = state.pins.find((p) => p.id === pinId);
          if (!pin) return;
          pin.t = tVal;
        }
        callbacks.onUpdateMeasure();
        return callbacks.onRedrawOverlays();
      }
      if (drag.mode === "box") {
        state.boxSelect = {
          groupName,
          x0: drag.x0,
          x1: relX * (devicePixelRatio || 1) + plot.bbox.left,
        };
        return callbacks.onRedrawOverlays();
      }
      if (drag.mode === "pan-y") {
        const dy = event.clientY - drag.y;
        if (Math.abs(dy) > 2) applyYPan(dy, drag.yMin, drag.yMax, rect.height);
        return;
      }
      const dx = event.clientX - drag.x;
      const dy = event.clientY - drag.y;
      if (!drag.panY && Math.abs(dy) > 4) drag.panY = true;
      if (!drag.panX && Math.abs(dx) > (drag.panY ? 12 : 4)) drag.panX = true;
      if (drag.panY) applyYPan(dy, drag.yMin, drag.yMax, rect.height);
      if (drag.panX) {
        callbacks.onStopFollowing();
        state.viewEnd =
          drag.end - (dx / Math.max(1, over.clientWidth)) * spanSeconds(state.division);
        callbacks.onRefresh();
      }
    },
    { signal },
  );

  window.addEventListener(
    "mouseup",
    (event) => {
      if (!drag) return;
      setCursor("default");
      if (drag.mode === "box" && state.boxSelect) {
        const dpr = devicePixelRatio || 1;
        const p0 = (Math.min(state.boxSelect.x0, state.boxSelect.x1) - plot.bbox.left) / dpr;
        const p1 = (Math.max(state.boxSelect.x0, state.boxSelect.x1) - plot.bbox.left) / dpr;
        state.boxSelect = null;
        if (p1 - p0 > 8) {
          const t0 = plot.posToVal(p0, "x");
          const t1 = plot.posToVal(p1, "x");
          if (callbacks.onSelectRange) callbacks.onSelectRange(t0, t1, groupName, event.shiftKey);
          else callbacks.onZoomToRange(t0, t1);
        } else {
          callbacks.onRedrawOverlays();
        }
      } else if (drag.mode === "pan-xy") {
        if (drag.panX) callbacks.onRefresh();
        else if (
          drag.button === 0 &&
          !drag.panY &&
          Math.abs(event.clientX - drag.x) < 4 &&
          Math.abs(event.clientY - drag.y) < 4
        ) {
          callbacks.onPlaceSampleCursor(
            plot.posToVal(clampRelX(event.clientX, over.getBoundingClientRect()), "x"),
          );
        }
      }
      drag = null;
    },
    { signal },
  );

  return ac;
}
