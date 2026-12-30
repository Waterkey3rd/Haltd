/**
 * Declarative Timeline Canvas Workspace: Overview scrubber, Session banner,
 * Track list orchestrator, Legend resizer, InspectorDock, Shared X-axis, and SelectionCapsule.
 */

import { useEffect, useLayoutEffect, useRef, useState } from "preact/hooks";
import { t } from "../../i18n";
import { KitIcon } from "../../kit/ui";
import { attachSharedAxisInteractions } from "../cursors";
import { spanSeconds } from "../math";
import { attachOverviewScrubber } from "../overview";
import { SelectionCapsule } from "../SelectionCapsule";
import { effectiveGroupOf, LEGEND_WIDTH_KEY, type TrackRow } from "../state";
import type { TimelineStore } from "../store";
import { stopFollowing } from "../toolbar";
import { bindTracksDomRefs, syncMountedTracksFrame } from "../tracks";
import { CLOSE_ICON_PATH } from "./AnchoredPopover";
import { EmptyGuide } from "./EmptyGuide";
import { InspectorDock } from "./InspectorDock";
import { TrackRowView } from "./TrackRow";

export function TrackWorkspace({ store }: { store: TimelineStore }) {
  void store.uiRev.value;
  void store.localeTick.value;
  void store.registry.version.value;
  const tracksRev = store.tracksRev.value;
  const banner = store.sessionBanner.value;
  const dragging = store.dragging.value;
  const { state } = store;

  const workspaceRef = useRef<HTMLElement>(null);
  const scrollRef = useRef<HTMLElement>(null);
  const axisCanvasRef = useRef<HTMLCanvasElement>(null);
  const mountedTracksRef = useRef(new Map<string, TrackRow>());
  const [newDropHover, setNewDropHover] = useState(false);
  const [legendResizing, setLegendResizing] = useState(false);

  useEffect(() => {
    try {
      const saved = Number(localStorage.getItem(LEGEND_WIDTH_KEY));
      if (saved >= 200 && saved <= 440) {
        document.documentElement.style.setProperty("--legend-width", `${saved}px`);
      }
    } catch {
      // Ignore storage errors
    }
  }, []);

  useEffect(() => {
    bindTracksDomRefs({
      getTracksScroll: () => scrollRef.current,
      getSharedAxisCanvas: () => axisCanvasRef.current,
    });
    const scroll = scrollRef.current;
    const onScroll = () => {
      for (const tr of state.tracks) tr.overRect = null;
    };
    scroll?.addEventListener("scroll", onScroll, { passive: true });

    const axisCanvas = axisCanvasRef.current;
    if (axisCanvas) {
      attachSharedAxisInteractions(axisCanvas, state, () =>
        store.queryCtrl.scheduler.invalidate("readouts", "inspector", "overlays"),
      );
    }

    attachOverviewScrubber(state, (center) => {
      stopFollowing(state, () => store.bumpUi());
      state.viewEnd = center + spanSeconds(state.division) * 0.5;
      store.queryCtrl.requestRefresh();
    });

    const targets = [workspaceRef.current, scrollRef.current].filter(Boolean) as HTMLElement[];
    const ro =
      typeof ResizeObserver !== "undefined"
        ? new ResizeObserver(() => store.queryCtrl.scheduler.invalidate("layout"))
        : null;
    for (const el of targets) ro?.observe(el);

    return () => {
      ro?.disconnect();
      scroll?.removeEventListener("scroll", onScroll);
    };
  }, [store, state]);

  const trackNames = [...new Set(state.series.map((item) => effectiveGroupOf(state, item)))];
  if (state.selectedTrack === null || !trackNames.includes(state.selectedTrack)) {
    state.selectedTrack = trackNames[0] ?? null;
  }
  const trackGroups = trackNames.map((name) => ({
    name,
    members: state.series.filter((item) => effectiveGroupOf(state, item) === name),
  }));
  const trackOrderKey = trackNames.join("\0");

  useLayoutEffect(() => {
    state.tracks = trackNames
      .map((n) => mountedTracksRef.current.get(n))
      .filter((tr): tr is TrackRow => Boolean(tr));
    syncMountedTracksFrame(state);
  }, [trackOrderKey, tracksRev, state]);

  const startLegendResize = (e: MouseEvent) => {
    e.preventDefault();
    const root = document.documentElement;
    const startX = e.clientX;
    const startW = parseFloat(getComputedStyle(root).getPropertyValue("--legend-width")) || 265;
    setLegendResizing(true);
    const onMove = (ev: MouseEvent) => {
      const w = Math.max(200, Math.min(440, Math.round(startW + (ev.clientX - startX))));
      root.style.setProperty("--legend-width", `${w}px`);
      store.queryCtrl.scheduler.invalidate("layout");
    };
    const onUp = () => {
      setLegendResizing(false);
      const cur = parseFloat(getComputedStyle(root).getPropertyValue("--legend-width")) || 265;
      try {
        localStorage.setItem(LEGEND_WIDTH_KEY, String(Math.round(cur)));
      } catch {
        // Ignore storage errors
      }
      window.removeEventListener("mousemove", onMove);
      window.removeEventListener("mouseup", onUp);
    };
    window.addEventListener("mousemove", onMove);
    window.addEventListener("mouseup", onUp);
  };

  const handleNewTrackDrop = (e: DragEvent, ignoreRow: boolean) => {
    if (ignoreRow && (e.target as HTMLElement | null)?.closest(".track-row")) return;
    e.preventDefault();
    setNewDropHover(false);
    if (!state.dragging) return;
    if (state.dragging.kind === "series") {
      void store.seriesActions.moveSeriesToTrack(state.dragging.seriesId, null);
    } else {
      void store.seriesActions.plotRttSignalToTrack(state.dragging.signalName, null);
    }
    state.dragging = null;
    store.seriesActions.setDragging(false);
  };

  return (
    <div id="timeline-surface" class="workbench-timeline-wrap">
      <div id="overview-bar" title={t("tl.overview.title")}>
        <div class="overview-filter-wrap">
          <KitIcon
            path="M7 2.5a4.5 4.5 0 1 0 0 9 4.5 4.5 0 0 0 0-9zM10.5 10.5L13.5 13.5"
            size={14}
            class="icon"
            strokeWidth={1.5}
          />
          <input
            id="series-filter"
            type="search"
            placeholder={t("tl.filter.placeholder")}
            autocomplete="off"
            spellcheck={false}
            value={state.seriesFilter}
            onInput={(e) => store.setSeriesFilter((e.target as HTMLInputElement).value)}
          />
        </div>
        <div class="overview-track">
          <canvas id="overview-canvas" />
        </div>
        <span id="overview-range" class="overview-meta">
          0.00 s — 0.00 s
        </span>
      </div>

      {banner && (
        <div
          id="session-banner"
          class={`record-banner session-banner ${banner.variant === "warn" ? "is-warn" : "is-playback"}`}
        >
          <span id="session-banner-badge" class="rec-banner-badge">
            {banner.badge}
          </span>
          <span id="session-banner-text" class="mono">
            {banner.text}
          </span>
          <span class="spacer" />
          {banner.primaryLabel && banner.onPrimary && (
            <button
              type="button"
              id="session-banner-primary"
              class="mini-btn btn-primary"
              onClick={banner.onPrimary}
            >
              {banner.primaryLabel}
            </button>
          )}
          {banner.secondaryLabel && banner.onSecondary && (
            <button
              type="button"
              id="session-banner-secondary"
              class="mini-btn"
              onClick={banner.onSecondary}
            >
              {banner.secondaryLabel}
            </button>
          )}
          <button
            type="button"
            id="session-banner-close"
            class="mini-btn icon-only-mini"
            title={t("common.dismiss")}
            onClick={() => store.recordingUi.hideSessionBanner()}
          >
            <KitIcon path={CLOSE_ICON_PATH} size={13} class="icon" strokeWidth={1.5} />
          </button>
        </div>
      )}

      <main ref={workspaceRef} id="tracks-workspace">
        <section
          ref={scrollRef}
          id="tracks-scroll"
          aria-label="Signal tracks"
          onDragOver={(e) => {
            if (!state.dragging || (e.target as HTMLElement | null)?.closest(".track-row")) return;
            e.preventDefault();
            setNewDropHover(true);
          }}
          onDragLeave={() => setNewDropHover(false)}
          onDrop={(e) => handleNewTrackDrop(e, true)}
        >
          <hr
            id="legend-resizer"
            class={legendResizing ? "dragging" : undefined}
            aria-orientation="vertical"
            title={t("tl.legend.resizeTitle")}
            onMouseDown={startLegendResize}
          />

          <EmptyGuide store={store} hidden={state.series.length > 0} />

          <div id="tracks-list" hidden={trackGroups.length === 0}>
            {trackGroups.map((group) => (
              <TrackRowView
                key={group.name}
                store={store}
                name={group.name}
                members={group.members}
                mountedTracks={mountedTracksRef.current}
              />
            ))}
          </div>

          <section
            id="new-track-drop"
            aria-label={t("tl.empty.drop")}
            class={`new-track-drop${dragging ? " is-active" : ""}${newDropHover ? " is-hovered" : ""}`}
            onDragOver={(e) => {
              if (!state.dragging) return;
              e.preventDefault();
              setNewDropHover(true);
            }}
            onDragLeave={() => setNewDropHover(false)}
            onDrop={(e) => handleNewTrackDrop(e, false)}
          >
            {t("tl.empty.drop")}
          </section>
        </section>

        <div id="shared-axis-bar">
          <div class="shared-axis-left">
            <span class="badge" id="series-count" title={t("tl.axis.countTitle")}>
              {state.series.length}
            </span>
            <button
              type="button"
              id="btn-show-all"
              class="mini-btn"
              title={t("tl.axis.allTitle")}
              onClick={() => store.showAllSignals()}
            >
              {t("tl.axis.all")}
            </button>
            <button
              type="button"
              id="btn-hide-all"
              class="mini-btn"
              title={t("tl.axis.noneTitle")}
              onClick={() => store.hideAllSignals()}
            >
              {t("tl.axis.none")}
            </button>
            <button
              type="button"
              id="btn-clear-all"
              class="mini-btn danger-hover"
              title={t("tl.axis.clearTitle")}
              onClick={() => void store.clearAllSignals()}
            >
              {t("tl.axis.clear")}
            </button>
          </div>
          <div class="shared-axis-right">
            <canvas ref={axisCanvasRef} id="shared-axis-canvas" hidden={trackGroups.length === 0} />
          </div>
        </div>

        <InspectorDock store={store} />

        <SelectionCapsule store={store} workspaceRef={workspaceRef} />
      </main>
    </div>
  );
}
