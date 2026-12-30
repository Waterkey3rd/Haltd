/**
 * Unified declarative Timeline Inspector Dock (`#bottom-drawer` & `#inspector-tab-bar`),
 * RTT Signals Drawer, and reusable sandboxed Plugin Iframe / Modal Dialog host.
 */

import { useEffect, useRef } from "preact/hooks";
import { t } from "../../i18n";
import { KitIcon } from "../../kit/ui";
import { formatNumber } from "../math";
import { attachPluginIframeBridge, buildHostContextSnapshot } from "../plugins/bridge";
import type { PluginUiEntry } from "../plugins/permissions";
import type { TimelineStore } from "../store";
import { CLOSE_ICON_PATH, ModalBackdrop } from "./AnchoredPopover";

/** Declarative sandboxed `<iframe sandbox="allow-scripts">` wired with Bridge v2. */
export function PluginIframeFrame({
  store,
  panel,
  className = "plugin-drawer-iframe",
  active = true,
}: {
  store: TimelineStore;
  panel: PluginUiEntry;
  className?: string;
  active?: boolean;
}) {
  const iframeRef = useRef<HTMLIFrameElement>(null);

  useEffect(() => {
    const iframe = iframeRef.current;
    if (!iframe) return;
    store.registerPluginIframe(panel.id, iframe);
    const dispose = attachPluginIframeBridge(
      iframe,
      panel,
      store.client,
      (reason) => buildHostContextSnapshot(store.state, reason),
      store.pluginHostActions,
      store.state.streamBuffer,
      () => store.state.offlineView?.viewId,
    );
    return () => {
      dispose();
      store.registerPluginIframe(panel.id, null);
    };
  }, [store, panel.id, panel.uiUrl, panel.title, panel.allowedRpcs.join(",")]);

  useEffect(() => {
    if (active && iframeRef.current?.contentWindow) {
      iframeRef.current.contentWindow.postMessage(
        buildHostContextSnapshot(store.state, "view"),
        "*",
      );
    }
  }, [active, store.state]);

  return (
    <iframe
      ref={iframeRef}
      sandbox="allow-scripts"
      class={className}
      title={panel.title}
      src={panel.uiUrl}
      hidden={!active}
    />
  );
}

/** Declarative modal dialog for `slot: "dialog"` sandboxed plugins. */
export function PluginDialogModal({ store }: { store: TimelineStore }) {
  const panel = store.pluginDialog.value;
  if (!panel) return null;
  const close = () => {
    store.pluginDialog.value = null;
  };
  return (
    <ModalBackdrop onClose={close}>
      <div class="modal-card modal-wide plugin-dialog-card" role="dialog" aria-label={panel.title}>
        <div class="modal-header">
          <h3>{panel.title}</h3>
          <button
            type="button"
            class="mini-btn icon-only-mini"
            title={t("common.close")}
            onClick={close}
          >
            <KitIcon path={CLOSE_ICON_PATH} size={13} class="icon" strokeWidth={1.5} />
          </button>
        </div>
        <div class="modal-body plugin-dialog-body">
          <PluginIframeFrame store={store} panel={panel} className="plugin-dialog-iframe" active />
        </div>
      </div>
    </ModalBackdrop>
  );
}

/** Declarative Preact RTT signals drawer pane with drag-to-track support. */
export function RttDrawerPane({ store }: { store: TimelineStore }) {
  void store.uiRev.value;
  void store.localeTick.value;
  const signals = store.state.rttSignals;
  if (signals.length === 0) {
    return <div class="drawer-empty">{t("tl.rtt.empty")}</div>;
  }
  return (
    <ul id="rtt-signal-list" class="rtt-signal-list-reset">
      {signals.map((sig) => (
        <li
          key={sig.name}
          class="rtt-sig-row"
          draggable
          title={t("tl.rtt.dragTitle")}
          onDragStart={(e) => {
            store.state.dragging = { kind: "rtt", signalName: sig.name };
            if (e.dataTransfer) {
              e.dataTransfer.effectAllowed = "copyMove";
              e.dataTransfer.setData("text/plain", `rtt:${sig.name}`);
            }
            store.seriesActions.setDragging(true);
          }}
          onDragEnd={() => {
            store.state.dragging = null;
            store.seriesActions.setDragging(false);
          }}
        >
          <span class="mono rtt-sig-name">{sig.name}</span>
          <span class="mono rtt-sig-val">
            {sig.value !== null ? formatNumber(sig.value, 5) : "—"}
          </span>
          <button
            type="button"
            class="mini-btn"
            onClick={() =>
              sig.seriesId === null
                ? void store.seriesActions.plotRttSignalToTrack(sig.name, null)
                : store.seriesActions.removeRttSeries(sig.seriesId)
            }
          >
            {sig.seriesId === null ? t("tl.rtt.plotBtn") : t("rtt.removeTimeline")}
          </button>
        </li>
      ))}
    </ul>
  );
}

/** Extension-driven bottom inspector drawer & tab strip. */
export function InspectorDock({ store }: { store: TimelineStore }) {
  void store.uiRev.value;
  void store.localeTick.value;
  void store.registry.version.value;
  const activeTabId = store.activeDrawer.value;
  const tabs = store.registry.getInspectorTabs();
  const activeTab = tabs.find((tab) => tab.id === activeTabId) ?? null;

  const mountedSetRef = useRef(new Set<string>());
  if (activeTab) mountedSetRef.current.add(activeTab.id);

  return (
    <>
      <section
        id="bottom-drawer"
        class={activeTab?.tall ? "drawer-tall" : undefined}
        hidden={!activeTab}
      >
        <div class="drawer-header">
          <span class="drawer-title">{t("tl.inspector.title")}</span>
          <span class="spacer" />
          <button
            type="button"
            id="drawer-close"
            class="mini-btn icon-only-mini"
            title={t("tl.inspector.close")}
            onClick={() => store.closeDrawer()}
          >
            <KitIcon path={CLOSE_ICON_PATH} size={13} class="icon" strokeWidth={1.5} />
          </button>
        </div>
        {tabs.map((tab) => {
          const isOpen = activeTab?.id === tab.id;
          const keepAlive = tab.id === "fft" || Boolean(tab.pluginId);
          if (!isOpen && !(keepAlive && mountedSetRef.current.has(tab.id))) return null;
          const paneCls =
            tab.id === "fft"
              ? "drawer-pane fft-drawer-pane"
              : tab.pluginId
                ? "drawer-pane plugin-drawer-pane"
                : "drawer-pane";
          return (
            <div
              key={tab.id}
              id={tab.pluginId ? undefined : `drawer-${tab.id}`}
              class={paneCls}
              hidden={!isOpen}
            >
              {tab.render()}
            </div>
          );
        })}
      </section>

      <div id="inspector-tab-bar" class="inspector-tab-bar">
        {tabs.map((tab) => {
          const badge = tab.badge?.();
          const isPlugin = Boolean(tab.pluginId);
          return (
            <button
              key={tab.id}
              type="button"
              id={isPlugin ? undefined : `tab-${tab.id}`}
              data-plugin-tab={isPlugin ? tab.pluginId : undefined}
              class={`mini-btn${isPlugin ? " plugin-drawer-tab" : ""}`}
              aria-pressed={activeTab?.id === tab.id}
              title={tab.tooltip?.() ?? tab.title()}
              onClick={() => store.toggleDrawer(tab.id)}
            >
              <span>{tab.title()}</span>
              {badge !== null && badge !== undefined && (
                <span id={isPlugin ? undefined : `${tab.id}-badge-count`}>{badge}</span>
              )}
            </button>
          );
        })}
      </div>
    </>
  );
}
