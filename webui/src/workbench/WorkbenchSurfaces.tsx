/**
 * Lazy-mounted Single-Page Workbench host for Console (RTT/UART), Live Watch,
 * and Info surfaces — all sharing ONE `Client` WebSocket (0 reconnects).
 *
 * Supports both full-screen surface switching (`?surface=console|watch|info`)
 * and simultaneous Split Pane docking alongside Timeline (`split=console|watch`).
 */

import "../rtt.css";
import "../views/info/info.css";
import "../views/liveWatch/liveWatch.css";
import { render } from "preact";
import { useEffect, useMemo, useRef, useState } from "preact/hooks";
import type { Client } from "../client";
import { t } from "../i18n";
import { InfoApp } from "../views/info/InfoApp";
import { createInfoTransport } from "../views/info/transport";
import { LiveWatchApp } from "../views/liveWatch/LiveWatchApp";
import { createWatchTransport, type WatchTransport } from "../views/liveWatch/transport";
import { ConsoleSurface } from "./ConsoleSurface";
import {
  activeSurfaceSignal,
  type SplitSurface,
  splitSurfaceSignal,
  type WorkbenchSurface,
  workbenchLocaleSignal,
} from "./surface";

export interface WorkbenchSurfacesDeps {
  client: Client;
  getWorkspace: () => string | null;
  onSelectSurface: (surface: WorkbenchSurface) => void;
  onSetSplit: (split: SplitSurface) => void;
  onOpenPlugins: () => void;
  onPlotChanged: () => void;
}

function WorkbenchSurfacesRoot(props: { deps: WorkbenchSurfacesDeps }) {
  const { deps } = props;
  const surface = activeSurfaceSignal.value;
  const split = splitSurfaceSignal.value;
  const localeTick = workbenchLocaleSignal.value;
  void localeTick;

  const isSplit = surface === "timeline" && split !== null;
  const consoleVisible = surface === "console" || (isSplit && split === "console");
  const watchVisible = surface === "watch" || (isSplit && split === "watch");
  const infoVisible = surface === "info";

  const [mounted, setMounted] = useState({
    console: consoleVisible,
    watch: watchVisible,
    info: infoVisible,
  });

  useEffect(() => {
    setMounted((prev) => {
      if (
        (consoleVisible && !prev.console) ||
        (watchVisible && !prev.watch) ||
        (infoVisible && !prev.info)
      ) {
        return {
          console: prev.console || consoleVisible,
          watch: prev.watch || watchVisible,
          info: prev.info || infoVisible,
        };
      }
      return prev;
    });
  }, [consoleVisible, watchVisible, infoVisible]);

  const watchActiveRef = useRef(watchVisible);
  watchActiveRef.current = watchVisible;

  const pendingWatchExprsRef = useRef<string[]>([]);
  const watchTransportRef = useRef<WatchTransport | null>(null);

  const watchTransport = useMemo(() => {
    if (!mounted.watch) return null;
    const tr = createWatchTransport({
      client: deps.client,
      getWorkspace: deps.getWorkspace,
      isActive: () => watchActiveRef.current,
      onPlotAdded: deps.onPlotChanged,
      hideNav: true,
    });
    watchTransportRef.current = tr;
    return tr;
  }, [mounted.watch, deps.client, deps.getWorkspace, deps.onPlotChanged]);

  useEffect(() => {
    if (!watchTransport) return;
    const queued = pendingWatchExprsRef.current.splice(0);
    for (const expr of queued) {
      watchTransport.send({ type: "add", expr });
    }
    return () => {
      watchTransport.dispose?.();
      if (watchTransportRef.current === watchTransport) {
        watchTransportRef.current = null;
      }
    };
  }, [watchTransport]);

  const infoTransport = useMemo(() => {
    if (!mounted.info) return null;
    return createInfoTransport({
      client: deps.client,
      getWorkspace: deps.getWorkspace,
      hideNav: true,
      onAddToLiveWatch: (expr) => {
        if (watchTransportRef.current) {
          watchTransportRef.current.send({ type: "add", expr });
        } else {
          pendingWatchExprsRef.current.push(expr);
        }
        deps.onSelectSurface("watch");
      },
    });
  }, [mounted.info, deps]);

  useEffect(() => {
    return () => infoTransport?.dispose?.();
  }, [infoTransport]);

  const ws = deps.getWorkspace();

  return (
    <div class={`wb-alt-inner${isSplit ? " is-split" : ""}`}>
      {isSplit ? (
        <div class="wb-split-header">
          <span class="wb-split-title">{split === "console" ? t("nav.rtt") : t("nav.watch")}</span>
          <button
            type="button"
            class="mini-btn"
            onClick={() => deps.onSetSplit(split === "console" ? "watch" : "console")}
          >
            {split === "console" ? t("nav.watch") : t("nav.rtt")}
          </button>
          <span class="spacer" />
          <button
            type="button"
            class="mini-btn"
            onClick={() => {
              const target = split;
              deps.onSetSplit(null);
              if (target) deps.onSelectSurface(target);
            }}
          >
            ⤢
          </button>
          <button
            type="button"
            class="mini-btn icon-only-mini"
            title={t("common.close")}
            aria-label={t("common.close")}
            onClick={() => deps.onSetSplit(null)}
          >
            ×
          </button>
        </div>
      ) : null}

      <div class="wb-surface-pane" hidden={!consoleVisible}>
        {mounted.console ? (
          <ConsoleSurface
            client={deps.client}
            active={consoleVisible}
            workspace={ws}
            localeTick={localeTick}
            compact={isSplit}
            onOpenPlugins={deps.onOpenPlugins}
            onPlotChanged={deps.onPlotChanged}
          />
        ) : null}
      </div>

      <div class="wb-surface-pane wb-watch-pane" hidden={!watchVisible}>
        {watchTransport ? <LiveWatchApp transport={watchTransport} /> : null}
      </div>

      <div class="wb-surface-pane wb-info-pane" hidden={!infoVisible}>
        {infoTransport ? <InfoApp transport={infoTransport} /> : null}
      </div>
    </div>
  );
}

export function mountWorkbenchSurfaces(host: HTMLElement | null, deps: WorkbenchSurfacesDeps) {
  if (host) {
    render(<WorkbenchSurfacesRoot deps={deps} />, host);
  }
  return {
    dispose() {
      if (host) render(null, host);
    },
  };
}
