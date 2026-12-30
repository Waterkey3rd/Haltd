/**
 * Timeline Canvas Workspace: Overview scrubber, Session banner, Empty Guide,
 * Track list, Legend resizer, Shared X-axis, InspectorDock, and SelectionCapsule.
 */

import { useEffect, useLayoutEffect, useRef, useState } from "preact/hooks";
import { t } from "../../i18n";
import { KIT_ICONS, KitIcon } from "../../kit/ui";
import { attachSharedAxisInteractions } from "../cursors";
import { spanSeconds } from "../math";
import { attachOverviewScrubber } from "../overview";
import { SelectionCapsule } from "../SelectionCapsule";
import { effectiveGroupOf, LEGEND_WIDTH_KEY, type TrackRow } from "../state";
import type { TimelineStore } from "../store";
import { stopFollowing } from "../toolbar";
import { bindTracksDomRefs, syncMountedTracksFrame } from "../tracks";
import { InspectorDock } from "./InspectorDock";
import { TrackRowView } from "./TrackRow";

type TKey = Parameters<typeof t>[0];

function EmptyGuide({ store, hidden }: { store: TimelineStore; hidden: boolean }) {
  const runs = store.runs.value;
  const presets = store.presets.value.presets;
  const paths: ReadonlyArray<[string, TKey, TKey, () => void, boolean?]> = [
    [
      "empty-focus-expr",
      "tl.empty.pathLiveTitle",
      "tl.empty.pathLiveDesc",
      store.focusExprInput,
      true,
    ],
    [
      "empty-open-rtt",
      "tl.empty.pathStreamTitle",
      "tl.empty.pathStreamDesc",
      () => store.toggleDrawer("rtt"),
    ],
    [
      "empty-open-presets",
      "tl.empty.pathPresetTitle",
      "tl.empty.pathPresetDesc",
      () => store.openPopover("presets"),
    ],
  ];
  const hints: ReadonlyArray<[string, TKey]> = [
    ["⌘K", "tl.empty.kbdCmd"],
    ["Wheel", "tl.empty.kbdScroll"],
    ["Ctrl+Wheel", "tl.empty.kbdZoom"],
    ["Ctrl+Drag", "tl.empty.kbdBox"],
    ["A/B", "tl.empty.kbdMeasure"],
  ];

  return (
    <div id="empty" hidden={hidden}>
      <div class="ui-col empty-card">
        <div class="ui-row" style="gap:12px">
          <div class="empty-icon">
            <KitIcon
              path="M2 14h4l3-9 4 14 3-8h3l3 3"
              size={24}
              viewBox="0 0 24 24"
              strokeWidth={1.8}
            />
          </div>
          <div>
            <h3>{t("tl.empty.heading")}</h3>
            <p id="empty-status-hint">{t("tl.empty.body")}</p>
          </div>
        </div>
        <div class="empty-paths">
          {paths.map(([id, titleKey, descKey, run, primary]) => (
            <button
              key={id}
              type="button"
              id={id}
              class={`empty-path-card${primary ? " is-primary" : ""}`}
              onClick={run}
            >
              <strong>{t(titleKey)}</strong>
              <span>{t(descKey)}</span>
            </button>
          ))}
        </div>
        {runs.length > 0 && (
          <div id="empty-runs" class="ui-col empty-runs">
            <div class="menu-section-title">{t("tl.empty.recentRuns")}</div>
            <div class="ui-row" style="flex-wrap:wrap">
              {runs.slice(0, 4).map((run) => (
                <button
                  key={run.dir}
                  type="button"
                  class="empty-run-chip"
                  title={run.dir}
                  onClick={() => void store.openRecordingSource(run.dir)}
                >
                  <span class="mono">{run.runId.slice(-8)}</span>
                  <span class="muted" style="font-size:10.5px">
                    {run.modifiedUnixMs
                      ? new Date(run.modifiedUnixMs).toLocaleTimeString([], {
                          hour: "2-digit",
                          minute: "2-digit",
                        })
                      : ""}
                  </span>
                </button>
              ))}
            </div>
          </div>
        )}
        {presets.length > 0 && (
          <div id="empty-presets" class="ui-row empty-presets">
            <span class="muted" style="font-size:11.5px;margin-right:4px">
              {t("tl.presets.workspaceLabel")}
            </span>
            {presets.slice(0, 8).map((p) => (
              <button
                key={p.name}
                type="button"
                class="mini-btn"
                onClick={() => void store.presetController.applyPreset(p, true)}
              >
                {`${p.name} (${p.signals.length}${p.rateHz !== null ? ` · ${p.rateHz} Hz` : ""})`}
              </button>
            ))}
          </div>
        )}
        <div class="ui-row empty-shortcuts">
          {hints.map(([kbd, key]) => (
            <span key={kbd}>
              <kbd>{kbd}</kbd> {t(key)}
            </span>
          ))}
        </div>
      </div>
    </div>
  );
}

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
      if (saved >= 200 && saved <= 440)
        document.documentElement.style.setProperty("--legend-width", `${saved}px`);
    } catch {}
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
    if (axisCanvasRef.current) {
      attachSharedAxisInteractions(axisCanvasRef.current, state, () =>
        store.queryCtrl.scheduler.invalidate("readouts", "inspector", "overlays"),
      );
    }
    attachOverviewScrubber(state, (center) => {
      stopFollowing(state, store.bumpUi);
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
  if (state.selectedTrack === null || !trackNames.includes(state.selectedTrack))
    state.selectedTrack = trackNames[0] ?? null;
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
      root.style.setProperty(
        "--legend-width",
        `${Math.max(200, Math.min(440, Math.round(startW + (ev.clientX - startX))))}px`,
      );
      store.queryCtrl.scheduler.invalidate("layout");
    };
    const onUp = () => {
      setLegendResizing(false);
      try {
        localStorage.setItem(
          LEGEND_WIDTH_KEY,
          String(
            Math.round(
              parseFloat(getComputedStyle(root).getPropertyValue("--legend-width")) || 265,
            ),
          ),
        );
      } catch {}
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
    if (state.dragging.kind === "series")
      void store.seriesActions.moveSeriesToTrack(state.dragging.seriesId, null);
    else void store.seriesActions.plotRttSignalToTrack(state.dragging.signalName, null);
    state.dragging = null;
    store.seriesActions.setDragging(false);
  };

  return (
    <div id="timeline-surface" class="ui-col workbench-timeline-wrap">
      <div id="overview-bar" class="ui-row" title={t("tl.overview.title")}>
        <div class="ui-row overview-filter-wrap">
          <KitIcon path={KIT_ICONS.search} size={14} class="icon" strokeWidth={1.5} />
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
        <span id="overview-range" class="overview-meta mono">
          0.00 s — 0.00 s
        </span>
      </div>

      {banner && (
        <div
          id="session-banner"
          class={`ui-row record-banner session-banner ${banner.variant === "warn" ? "is-warn" : "is-playback"}`}
        >
          <span id="session-banner-badge" class="rec-banner-badge mono">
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
            onClick={store.hideSessionBanner}
          >
            <KitIcon path={KIT_ICONS.close} size={13} class="icon" strokeWidth={1.5} />
          </button>
        </div>
      )}

      <main ref={workspaceRef} id="tracks-workspace" class="ui-col">
        <section
          ref={scrollRef}
          id="tracks-scroll"
          class="ui-col"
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
          <div id="tracks-list" class="ui-col" hidden={trackGroups.length === 0}>
            {trackGroups.map((g) => (
              <TrackRowView
                key={g.name}
                store={store}
                name={g.name}
                members={g.members}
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
          <div class="ui-row shared-axis-left">
            <span class="badge mono" id="series-count" title={t("tl.axis.countTitle")}>
              {state.series.length}
            </span>
            <button
              type="button"
              id="btn-show-all"
              class="mini-btn"
              title={t("tl.axis.allTitle")}
              onClick={store.showAllSignals}
            >
              {t("tl.axis.all")}
            </button>
            <button
              type="button"
              id="btn-hide-all"
              class="mini-btn"
              title={t("tl.axis.noneTitle")}
              onClick={store.hideAllSignals}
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
