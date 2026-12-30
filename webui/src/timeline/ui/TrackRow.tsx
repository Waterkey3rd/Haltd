/**
 * Declarative Timeline Track Row: persistent 60fps CanvasPlot mount,
 * declarative Legend header/signals with 60fps direct readout Refs,
 * Y-axis scale controls, drag/drop, and height resizer.
 */

import { useEffect, useLayoutEffect, useRef, useState } from "preact/hooks";
import type { SeriesInfo } from "../../client";
import { t } from "../../i18n";
import { CanvasPlot } from "../canvasPlot";
import { drawTrackOverlay } from "../cursors";
import { attachTrackInteractions } from "../interactions";
import {
  describeModeBadge,
  isOfflineQueuedSeries,
  splitSignalName,
  uniformTrackBadge,
} from "../legend";
import { formatNumber } from "../math";
import {
  colorOf,
  DEFAULT_TRACK_HEIGHT,
  getGroupYScale,
  isSeriesVisible,
  MAX_TRACK_HEIGHT,
  MIN_TRACK_HEIGHT,
  type ReadoutRef,
  saveTrackHeights,
  type TrackRow,
  toHexColor,
  Y_AXIS_SIZE,
} from "../state";
import type { TimelineStore } from "../store";
import { measureCanvasWrapWidth, resizeAllTracks } from "../tracks";

export function TrackRowView({
  store,
  name,
  members,
  mountedTracks,
}: {
  store: TimelineStore;
  name: string;
  members: SeriesInfo[];
  mountedTracks: Map<string, TrackRow>;
}) {
  const { state, seriesActions } = store;
  const rowRef = useRef<HTMLDivElement>(null);
  const canvasWrapRef = useRef<HTMLDivElement>(null);
  const overlayRef = useRef<HTMLCanvasElement>(null);
  const readoutsRef = useRef(new Map<number, ReadoutRef>());
  const trackObjRef = useRef<TrackRow | null>(null);
  const [dropHover, setDropHover] = useState(false);
  const [resizing, setResizing] = useState(false);

  const yCfg = getGroupYScale(state, name);
  const [yMinText, setYMinText] = useState(() => formatNumber(yCfg.min, 4));
  const [yMaxText, setYMaxText] = useState(() => formatNumber(yCfg.max, 4));

  useEffect(() => {
    setYMinText(formatNumber(yCfg.min, 4));
    setYMaxText(formatNumber(yCfg.max, 4));
  }, [yCfg.auto, yCfg.min, yCfg.max]);

  useLayoutEffect(() => {
    const rowEl = rowRef.current;
    const wrapEl = canvasWrapRef.current;
    const overlayEl = overlayRef.current;
    if (!rowEl || !wrapEl || !overlayEl) return;

    const heightPx = state.trackHeights.get(name) ?? DEFAULT_TRACK_HEIGHT;
    let trackObj: TrackRow | null = null;
    const plot = new CanvasPlot(wrapEl, {
      width: measureCanvasWrapWidth(wrapEl),
      height: getGroupYScale(state, name).collapsed ? 80 : heightPx,
      padding: { top: 6, right: 8, bottom: 2, left: Y_AXIS_SIZE },
      onDraw: () => {
        if (trackObj) drawTrackOverlay(state, trackObj);
      },
    });
    wrapEl.append(overlayEl);

    trackObj = {
      name,
      members,
      plot,
      overlayCanvas: overlayEl,
      overRect: null,
      element: rowEl,
      canvasWrap: wrapEl,
      readouts: readoutsRef.current,
      heightPx,
      renderedHeightPx: heightPx,
      autoYCache: null,
    };
    trackObjRef.current = trackObj;
    mountedTracks.set(name, trackObj);

    const interactionAc = attachTrackInteractions(
      state,
      trackObj,
      seriesActions.interactionCallbacks,
    );
    const ro =
      typeof ResizeObserver !== "undefined"
        ? new ResizeObserver(() => store.queryCtrl.scheduler.invalidate("layout"))
        : null;
    ro?.observe(wrapEl);

    return () => {
      ro?.disconnect();
      interactionAc.abort();
      if (mountedTracks.get(name) === trackObj) mountedTracks.delete(name);
      trackObjRef.current = null;
      plot.destroy();
    };
  }, [name, store, mountedTracks]);

  if (trackObjRef.current) trackObjRef.current.members = members;

  const commitManualY = (loRaw: string, hiRaw: string) => {
    const lo = Number(loRaw);
    const hi = Number(hiRaw);
    if (Number.isFinite(lo) && Number.isFinite(hi) && hi > lo) {
      seriesActions.setManualYRange(name, lo, hi);
    }
  };

  const startResize = (e: MouseEvent) => {
    if (e.button !== 0 || yCfg.collapsed || !trackObjRef.current) return;
    e.preventDefault();
    const tr = trackObjRef.current;
    const startY = e.clientY;
    const startH = tr.renderedHeightPx;
    setResizing(true);
    const onMove = (ev: MouseEvent) => {
      const nextH = Math.max(
        MIN_TRACK_HEIGHT,
        Math.min(MAX_TRACK_HEIGHT, Math.round(startH + (ev.clientY - startY))),
      );
      if (nextH === tr.heightPx) return;
      tr.heightPx = nextH;
      state.trackHeights.set(name, nextH);
      resizeAllTracks(state);
    };
    const onUp = () => {
      setResizing(false);
      saveTrackHeights(state.trackHeights);
      window.removeEventListener("mousemove", onMove);
      window.removeEventListener("mouseup", onUp);
    };
    window.addEventListener("mousemove", onMove);
    window.addEventListener("mouseup", onUp);
  };

  const uniformBadge = uniformTrackBadge(members, state.derivedOverlay);
  const filter = state.seriesFilter.trim().toLowerCase();

  return (
    <section
      ref={rowRef}
      data-track={name}
      aria-label={name}
      class={[
        "track-row",
        yCfg.collapsed && "is-collapsed",
        state.selectedTrack === name && "is-selected",
        dropHover && "is-drop-target",
      ]
        .filter(Boolean)
        .join(" ")}
      onDragOver={(e) => {
        if (!state.dragging) return;
        e.preventDefault();
        if (e.dataTransfer) {
          e.dataTransfer.dropEffect = state.dragging.kind === "rtt" ? "copy" : "move";
        }
        if (!dropHover) setDropHover(true);
      }}
      onDragLeave={(e) => {
        if (!rowRef.current?.contains(e.relatedTarget as Node | null)) setDropHover(false);
      }}
      onDrop={(e) => {
        e.preventDefault();
        setDropHover(false);
        if (!state.dragging) return;
        if (state.dragging.kind === "series") {
          void seriesActions.moveSeriesToTrack(state.dragging.seriesId, name);
        } else {
          void seriesActions.plotRttSignalToTrack(state.dragging.signalName, name);
        }
        state.dragging = null;
        seriesActions.setDragging(false);
      }}
    >
      <div class="track-body">
        <div
          class="track-legend"
          role="listbox"
          aria-label={name}
          onMouseDown={() => seriesActions.selectTrack(name)}
        >
          <div class="track-legend-header">
            <button
              type="button"
              class="mini-btn track-collapse-btn"
              title={t("tl.track.collapseTitle")}
              onClick={(e) => {
                e.stopPropagation();
                seriesActions.toggleCollapse(name);
              }}
            >
              {yCfg.collapsed ? "▸" : "▾"}
            </button>
            <span class="track-title" title={name}>
              {name}
            </span>
            {uniformBadge && (
              <span
                class={`source-badge ${uniformBadge.modeCls} track-rate-badge`}
                title={uniformBadge.title}
              >
                {uniformBadge.label}
              </span>
            )}
            <button
              type="button"
              class="mini-btn"
              title={t("tl.track.autoYTitle")}
              aria-pressed={!yCfg.auto}
              onClick={(e) => {
                e.stopPropagation();
                seriesActions.toggleAutoY(name);
              }}
            >
              {t(yCfg.auto ? "tl.track.autoY" : "tl.track.lockY")}
            </button>
          </div>

          <div class="track-y-range" hidden={yCfg.auto}>
            <input
              type="number"
              step="any"
              title={t("tl.track.yMinTitle")}
              value={yMinText}
              onInput={(e) => setYMinText((e.target as HTMLInputElement).value)}
              onChange={(e) => commitManualY((e.target as HTMLInputElement).value, yMaxText)}
            />
            <span>..</span>
            <input
              type="number"
              step="any"
              title={t("tl.track.yMaxTitle")}
              value={yMaxText}
              onInput={(e) => setYMaxText((e.target as HTMLInputElement).value)}
              onChange={(e) => commitManualY(yMinText, (e.target as HTMLInputElement).value)}
            />
          </div>

          <div class="track-signal-list">
            {members.map((item) => {
              const color = colorOf(state, item);
              const visible = isSeriesVisible(state, item);
              const offlineQueued = isOfflineQueuedSeries(item);
              const hasRealError = Boolean(item.error) && !offlineQueued;
              const filteredOut =
                Boolean(filter) &&
                !`${item.name} ${item.root} ${item.group ?? ""} ${item.actualMode}`
                  .toLowerCase()
                  .includes(filter);
              const { prefix, tail } = splitSignalName(item.name);
              const badgeInfo = describeModeBadge(item, state.derivedOverlay);
              const dec = store.registry.matchSignalDecoration(item.name);
              const selected = state.selectedSeriesId === item.seriesId;

              return (
                <div
                  key={item.seriesId}
                  role="option"
                  tabIndex={0}
                  aria-selected={selected}
                  draggable
                  class={[
                    "legend-signal-row",
                    !visible && "is-hidden",
                    selected && "is-selected",
                    hasRealError && "is-broken",
                    filteredOut && "is-filtered-out",
                  ]
                    .filter(Boolean)
                    .join(" ")}
                  title={
                    hasRealError
                      ? t("tl.legend.errorTitle", { error: item.error ?? "", expr: item.root })
                      : offlineQueued
                        ? t("tl.legend.offlineTitle", { expr: item.root })
                        : t("tl.legend.dragTitle", { expr: item.root })
                  }
                  onClick={(e) => {
                    e.stopPropagation();
                    seriesActions.selectSignal(item, name);
                  }}
                  onKeyDown={(e) => {
                    if (e.key === "Enter" || e.key === " ") {
                      e.preventDefault();
                      seriesActions.selectSignal(item, name);
                    }
                  }}
                  onContextMenu={(e) => {
                    e.preventDefault();
                    e.stopPropagation();
                    seriesActions.selectSignal(item, name);
                    seriesActions.openSignalContextMenu(e, name, item);
                  }}
                  onDragStart={(e) => {
                    state.dragging = { kind: "series", seriesId: item.seriesId };
                    if (e.dataTransfer) {
                      e.dataTransfer.effectAllowed = "move";
                      e.dataTransfer.setData("text/plain", `series:${item.seriesId}`);
                    }
                    seriesActions.setDragging(true);
                  }}
                  onDragEnd={() => {
                    state.dragging = null;
                    seriesActions.setDragging(false);
                  }}
                >
                  <input
                    type="checkbox"
                    checked={visible}
                    style={{ accentColor: color }}
                    title={t("tl.legend.visTitle")}
                    onClick={(e) => e.stopPropagation()}
                    onChange={() => seriesActions.toggleSignalHide(item)}
                  />
                  <input
                    type="color"
                    class="legend-swatch"
                    value={toHexColor(color)}
                    title={t("tl.legend.colorTitle")}
                    onClick={(e) => e.stopPropagation()}
                    onChange={(e) =>
                      void seriesActions.applySeriesColor(
                        item,
                        (e.target as HTMLInputElement).value,
                      )
                    }
                  />
                  <span class="legend-sig-name mono">
                    {prefix && <span class="legend-sig-prefix">{prefix}</span>}
                    <span class="legend-sig-tail">{tail}</span>
                  </span>
                  {(!uniformBadge || hasRealError) && (
                    <span class={`source-badge ${badgeInfo.modeCls}`} title={badgeInfo.title}>
                      {badgeInfo.label}
                    </span>
                  )}
                  {dec?.badge && (
                    <span class={`source-badge plugin-dec-badge tone-${dec.badgeTone ?? "info"}`}>
                      {dec.badge}
                    </span>
                  )}
                  <span
                    class="legend-sig-val mono"
                    ref={(el) => {
                      if (el) {
                        const existing = readoutsRef.current.get(item.seriesId);
                        if (!existing || existing.el !== el) {
                          readoutsRef.current.set(item.seriesId, {
                            el,
                            lastText: el.textContent || "—",
                          });
                        }
                      } else {
                        readoutsRef.current.delete(item.seriesId);
                      }
                    }}
                  >
                    —
                  </span>
                  <span class="legend-sig-actions">
                    <button
                      type="button"
                      class={`mini-icon-btn solo-btn${state.soloSeriesId === item.seriesId ? " active" : ""}`}
                      title={t("tl.legend.soloTitle")}
                      onClick={(e) => {
                        e.stopPropagation();
                        seriesActions.toggleSignalSolo(item);
                      }}
                    >
                      S
                    </button>
                    <button
                      type="button"
                      class="mini-icon-btn remove-btn"
                      title={t("tl.legend.removeTitle")}
                      onClick={(e) => {
                        e.stopPropagation();
                        void seriesActions.removeSignal(item);
                      }}
                    >
                      ×
                    </button>
                  </span>
                </div>
              );
            })}
          </div>
        </div>

        <div class="track-plot">
          <div ref={canvasWrapRef} class="track-canvas-wrap">
            <canvas ref={overlayRef} class="track-overlay-canvas" />
          </div>
        </div>
      </div>

      <hr
        class={`track-resizer${resizing ? " dragging" : ""}`}
        aria-orientation="horizontal"
        title={t("tl.track.resizeTitle")}
        onMouseDown={startResize}
      />
    </section>
  );
}
