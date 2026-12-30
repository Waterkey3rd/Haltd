/**
 * Lazy-mounted host for Console (RTT/UART), Live Watch, Info, and plugin
 * `slot: "panel"` / `SurfaceContribution` surfaces sharing ONE `Client` WS.
 */

import "../../rtt.css";
import "../../views/info/info.css";
import "../../views/liveWatch/liveWatch.css";
import { useEffect, useMemo, useRef, useState } from "preact/hooks";
import { t } from "../../i18n";
import { InfoApp } from "../../views/info/InfoApp";
import { createInfoTransport } from "../../views/info/transport";
import { LiveWatchApp } from "../../views/liveWatch/LiveWatchApp";
import { createWatchTransport, type WatchTransport } from "../../views/liveWatch/transport";
import { ConsoleSurface } from "../../workbench/ConsoleSurface";
import type { TimelineStore } from "../store";

export function AltSurfaces({ store }: { store: TimelineStore }) {
  const surface = store.activeSurface.value;
  const split = store.splitSurface.value;
  const activePluginSurface = store.activePluginSurface.value;
  const localeTick = store.localeTick.value;
  void store.registry.version.value;

  const isSplit = activePluginSurface === null && surface === "timeline" && split !== null;
  const consoleVisible =
    activePluginSurface === null && (surface === "console" || (isSplit && split === "console"));
  const watchVisible =
    activePluginSurface === null && (surface === "watch" || (isSplit && split === "watch"));
  const infoVisible = activePluginSurface === null && surface === "info";
  const extSurfaces = store.registry.getSurfaces();

  const [mounted, setMounted] = useState({
    console: consoleVisible,
    watch: watchVisible,
    info: infoVisible,
  });
  const mountedPluginSurfacesRef = useRef(new Set<string>());
  if (activePluginSurface) mountedPluginSurfacesRef.current.add(activePluginSurface);

  useEffect(() => {
    setMounted((prev) =>
      (consoleVisible && !prev.console) ||
      (watchVisible && !prev.watch) ||
      (infoVisible && !prev.info)
        ? {
            console: prev.console || consoleVisible,
            watch: prev.watch || watchVisible,
            info: prev.info || infoVisible,
          }
        : prev,
    );
  }, [consoleVisible, watchVisible, infoVisible]);

  const watchActiveRef = useRef(watchVisible);
  watchActiveRef.current = watchVisible;
  const pendingWatchExprsRef = useRef<string[]>([]);
  const watchTransportRef = useRef<WatchTransport | null>(null);

  const watchTransport = useMemo(() => {
    if (!mounted.watch) return null;
    const tr = createWatchTransport({
      client: store.client,
      getWorkspace: () => store.state.workspace,
      isActive: () => watchActiveRef.current,
      onPlotAdded: () => void store.queryCtrl.loadSeries(),
      hideNav: true,
    });
    watchTransportRef.current = tr;
    return tr;
  }, [mounted.watch, store]);

  useEffect(() => {
    if (!watchTransport) return;
    for (const expr of pendingWatchExprsRef.current.splice(0)) {
      watchTransport.send({ type: "add", expr });
    }
    return () => {
      watchTransport.dispose?.();
      if (watchTransportRef.current === watchTransport) watchTransportRef.current = null;
    };
  }, [watchTransport]);

  const infoTransport = useMemo(() => {
    if (!mounted.info) return null;
    return createInfoTransport({
      client: store.client,
      getWorkspace: () => store.state.workspace,
      hideNav: true,
      onAddToLiveWatch: (expr) => {
        if (watchTransportRef.current) {
          watchTransportRef.current.send({ type: "add", expr });
        } else {
          pendingWatchExprsRef.current.push(expr);
        }
        store.selectSurface("watch");
      },
    });
  }, [mounted.info, store]);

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

        <div class="wb-surface-pane" hidden={!consoleVisible}>
          {mounted.console ? (
            <ConsoleSurface
              client={store.client}
              active={consoleVisible}
              workspace={store.state.workspace}
              localeTick={localeTick}
              compact={isSplit}
              onOpenPlugins={() => store.openPluginsModal()}
              onPlotChanged={() => void store.queryCtrl.loadSeries()}
            />
          ) : null}
        </div>

        <div class="wb-surface-pane wb-watch-pane" hidden={!watchVisible}>
          {watchTransport ? <LiveWatchApp transport={watchTransport} /> : null}
        </div>

        <div class="wb-surface-pane wb-info-pane" hidden={!infoVisible}>
          {infoTransport ? <InfoApp transport={infoTransport} /> : null}
        </div>

        {extSurfaces.map((surf) => {
          const visible = activePluginSurface === surf.id;
          if (!visible && !mountedPluginSurfacesRef.current.has(surf.id)) return null;
          return (
            <div key={surf.id} class="wb-surface-pane wb-plugin-panel-pane" hidden={!visible}>
              {surf.render({ compact: false, active: visible })}
            </div>
          );
        })}
      </div>
    </div>
  );
}
