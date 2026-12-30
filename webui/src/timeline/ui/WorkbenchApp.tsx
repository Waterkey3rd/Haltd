/**
 * Unified Single-Page Workbench Preact Root (`<WorkbenchApp>`), Status Footer,
 * and lazy-mounted secondary surfaces (Console, Live Watch, Info, Plugin Panels).
 */

import "../../rtt.css";
import "../../views/info/info.css";
import "../../views/liveWatch/liveWatch.css";
import { useEffect, useMemo, useRef, useState } from "preact/hooks";
import { getLocale, t } from "../../i18n";
import { FloatingMenu } from "../../kit/ui";
import { InfoApp } from "../../views/info/InfoApp";
import { createInfoTransport } from "../../views/info/transport";
import { LiveWatchApp } from "../../views/liveWatch/LiveWatchApp";
import { createWatchTransport, type WatchTransport } from "../../views/liveWatch/transport";
import { ConsoleSurface } from "../../workbench/ConsoleSurface";
import { CommandPaletteModal } from "../commandPalette";
import { registerBuiltinAndPluginExtensions } from "../extensions/builtinExtensions";
import { bindHoverReadoutEl } from "../legend";
import type { TimelineStore } from "../store";
import { PluginDialogModal } from "./InspectorDock";
import { TopPopovers } from "./Popovers";
import { TopBar } from "./TopBar";
import { TrackWorkspace } from "./TrackWorkspace";

const NOTABLE_EVENT_KINDS = new Set([1, 3, 4, 6, 7]);

function StatusFooter({ store }: { store: TimelineStore }) {
  void store.uiRev.value;
  void store.localeTick.value;
  void store.registry.version.value;
  const conn = store.connection.value;
  const notice = store.statusNotice.value;
  const rates = store.rates.value;
  const measure = store.measureText.value || t("tl.status.measureHint");
  const statusItems = store.registry.getStatusItems();
  const notableCount = store.state.allEvents.filter((e) => NOTABLE_EVENT_KINDS.has(e.kind)).length;
  const hoverRef = useRef<HTMLSpanElement>(null);

  useEffect(() => {
    bindHoverReadoutEl(hoverRef.current);
    return () => bindHoverReadoutEl(null);
  }, []);

  const dotCls =
    conn.tone === "connected" ? "connected" : conn.tone === "disconnected" ? "disconnected" : "";

  return (
    <footer id="status">
      <span id="connection" class="status-item">
        <span class={`status-dot ${dotCls}`} />
        {conn.text}
      </span>
      <span id="preview-note" role="status" class="status-item" hidden={!notice} title={notice}>
        {notice}
      </span>
      <span id="rates" class="status-item" title={rates.title}>
        {rates.text}
      </span>
      <span ref={hoverRef} id="hover-readout" class="status-item mono" />
      <span id="measure" class="status-item">
        {measure}
      </span>
      <span class="spacer" />
      {statusItems.map((item) => {
        const cls = `status-plugin-item tone-${item.tone ?? "neutral"}`;
        return item.onClick ? (
          <button
            key={item.id}
            type="button"
            class={`mini-btn ${cls}`}
            title={item.tooltip?.()}
            onClick={item.onClick}
          >
            {item.text()}
          </button>
        ) : (
          <span key={item.id} class={`status-item ${cls}`} title={item.tooltip?.()}>
            {item.text()}
          </span>
        );
      })}
      <button
        type="button"
        id="events-btn"
        class="mini-btn status-events-btn"
        title={t("tl.events.title")}
        onClick={(e) => {
          e.stopPropagation();
          store.togglePopover("events");
        }}
      >
        {t("tl.events.btn", { count: notableCount })}
      </button>
    </footer>
  );
}

function AltSurfaces({ store }: { store: TimelineStore }) {
  const surface = store.activeSurface.value;
  const split = store.splitSurface.value;
  const activePluginSurface = store.activePluginSurface.value;
  const localeTick = store.localeTick.value;
  void store.registry.version.value;

  const isSplit = activePluginSurface === null && surface === "timeline" && split !== null;
  const consoleVis =
    activePluginSurface === null && (surface === "console" || (isSplit && split === "console"));
  const watchVis =
    activePluginSurface === null && (surface === "watch" || (isSplit && split === "watch"));
  const infoVis = activePluginSurface === null && surface === "info";
  const extSurfaces = store.registry.getSurfaces();

  const [mounted, setMounted] = useState({ console: consoleVis, watch: watchVis, info: infoVis });
  const mountedPluginsRef = useRef(new Set<string>());
  if (activePluginSurface) mountedPluginsRef.current.add(activePluginSurface);

  useEffect(() => {
    setMounted((p) =>
      (consoleVis && !p.console) || (watchVis && !p.watch) || (infoVis && !p.info)
        ? { console: p.console || consoleVis, watch: p.watch || watchVis, info: p.info || infoVis }
        : p,
    );
  }, [consoleVis, watchVis, infoVis]);

  const watchActiveRef = useRef(watchVis);
  watchActiveRef.current = watchVis;
  const pendingWatchRef = useRef<string[]>([]);
  const watchTrRef = useRef<WatchTransport | null>(null);

  const watchTransport = useMemo(() => {
    if (!mounted.watch) return null;
    const tr = createWatchTransport({
      client: store.client,
      getWorkspace: () => store.state.workspace,
      isActive: () => watchActiveRef.current,
      onPlotAdded: () => void store.queryCtrl.loadSeries(),
      hideNav: true,
    });
    watchTrRef.current = tr;
    return tr;
  }, [mounted.watch, store]);

  useEffect(() => {
    if (!watchTransport) return;
    for (const expr of pendingWatchRef.current.splice(0))
      watchTransport.send({ type: "add", expr });
    return () => {
      watchTransport.dispose?.();
      if (watchTrRef.current === watchTransport) watchTrRef.current = null;
    };
  }, [watchTransport]);

  const infoTransport = useMemo(
    () =>
      mounted.info
        ? createInfoTransport({
            client: store.client,
            getWorkspace: () => store.state.workspace,
            hideNav: true,
            onAddToLiveWatch: (expr) => {
              if (watchTrRef.current) watchTrRef.current.send({ type: "add", expr });
              else pendingWatchRef.current.push(expr);
              store.selectSurface("watch");
            },
          })
        : null,
    [mounted.info, store],
  );
  useEffect(() => () => infoTransport?.dispose?.(), [infoTransport]);

  return (
    <div id="workbench-alt-surfaces" class="workbench-alt-surfaces">
      <div class={`wb-alt-inner${isSplit ? " is-split" : ""}`}>
        {isSplit && (
          <div class="wb-split-header">
            <span class="wb-split-title">
              {split === "console" ? t("nav.rtt") : t("nav.watch")}
            </span>
            <button
              type="button"
              class="mini-btn"
              onClick={() => store.setSplit(split === "console" ? "watch" : "console")}
            >
              {split === "console" ? t("nav.watch") : t("nav.rtt")}
            </button>
            <span class="spacer" />
            <button
              type="button"
              class="mini-btn"
              onClick={() => {
                const target = split;
                store.setSplit(null);
                if (target) store.selectSurface(target);
              }}
            >
              ⤢
            </button>
            <button
              type="button"
              class="mini-btn icon-only-mini"
              title={t("common.close")}
              aria-label={t("common.close")}
              onClick={() => store.setSplit(null)}
            >
              ×
            </button>
          </div>
        )}
        <div class="wb-surface-pane" hidden={!consoleVis}>
          {mounted.console && (
            <ConsoleSurface
              client={store.client}
              active={consoleVis}
              workspace={store.state.workspace}
              localeTick={localeTick}
              compact={isSplit}
              onOpenPlugins={() => store.openPluginsModal()}
              onPlotChanged={() => void store.queryCtrl.loadSeries()}
            />
          )}
        </div>
        <div class="wb-surface-pane wb-watch-pane" hidden={!watchVis}>
          {watchTransport && <LiveWatchApp transport={watchTransport} />}
        </div>
        <div class="wb-surface-pane wb-info-pane" hidden={!infoVis}>
          {infoTransport && <InfoApp transport={infoTransport} />}
        </div>
        {extSurfaces.map((surf) => {
          const vis = activePluginSurface === surf.id;
          if (!vis && !mountedPluginsRef.current.has(surf.id)) return null;
          return (
            <div key={surf.id} class="wb-surface-pane wb-plugin-panel-pane" hidden={!vis}>
              {surf.render({ compact: false, active: vis })}
            </div>
          );
        })}
      </div>
    </div>
  );
}

export function WorkbenchApp({ store }: { store: TimelineStore }) {
  const surface = store.activeSurface.value;
  const split = store.splitSurface.value;
  const pluginSurface = store.activePluginSurface.value;
  const localeTick = store.localeTick.value;
  const contextMenu = store.contextMenu.value;

  useEffect(() => {
    const disposeExt = registerBuiltinAndPluginExtensions(store);
    const disposeStore = store.start();
    return () => {
      disposeStore();
      disposeExt();
    };
  }, [store]);

  useEffect(() => {
    document.body.dataset.surface = pluginSurface ? "plugin-panel" : surface;
    document.body.dataset.split =
      !pluginSurface && surface === "timeline" && split ? split : "none";
  }, [surface, split, pluginSurface]);

  useEffect(() => {
    void localeTick;
    document.documentElement.lang = getLocale();
    document.title = t("tl.title");
  }, [localeTick]);

  const full = !store.minimalNonTimeline;
  return (
    <>
      {full && <TopBar store={store} />}
      <div id="workbench-stage" class="workbench-stage">
        {full && <TrackWorkspace store={store} />}
        <AltSurfaces store={store} />
      </div>
      {full && <StatusFooter store={store} />}
      {full && <TopPopovers store={store} />}
      {full && <CommandPaletteModal store={store} />}
      {full && (
        <FloatingMenu
          menu={contextMenu}
          onClose={() => {
            store.contextMenu.value = null;
          }}
        />
      )}
      {full && <PluginDialogModal store={store} />}
    </>
  );
}
