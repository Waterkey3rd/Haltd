/**
 * Bottom Inspector Dock (`#bottom-drawer` & `#inspector-tab-bar`),
 * RTT Signals Drawer, and sandboxed Plugin Iframe / Dialog host.
 */

import { useEffect, useRef } from "preact/hooks";
import { t } from "../../i18n";
import { KIT_ICONS, KitIcon } from "../../kit/ui";
import { formatNumber } from "../math";
import { attachPluginIframeBridge, buildHostContextSnapshot } from "../plugins/bridge";
import type { PluginUiEntry } from "../plugins/permissions";
import type { TimelineStore } from "../store";
import { ModalBackdrop } from "./Popovers";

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
    if (active) {
      iframeRef.current?.contentWindow?.postMessage(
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

export function PluginDialogModal({ store }: { store: TimelineStore }) {
  const panel = store.pluginDialog.value;
  if (!panel) return null;
  const close = () => {
    store.pluginDialog.value = null;
  };
  return (
    <ModalBackdrop onClose={close}>
      <div class="ui-col modal-card plugin-dialog-card" role="dialog" aria-label={panel.title}>
        <div class="ui-row modal-header">
          <h3>{panel.title}</h3>
          <button
            type="button"
            class="mini-btn icon-only-mini"
            title={t("common.close")}
            onClick={close}
          >
            <KitIcon path={KIT_ICONS.close} size={13} class="icon" strokeWidth={1.5} />
          </button>
        </div>
        <div class="modal-body plugin-dialog-body">
          <PluginIframeFrame store={store} panel={panel} className="plugin-dialog-iframe" active />
        </div>
      </div>
    </ModalBackdrop>
  );
}

export function RttDrawerPane({ store }: { store: TimelineStore }) {
  void store.uiRev.value;
  void store.localeTick.value;
  const signals = store.state.rttSignals;
  if (!signals.length) return <div class="drawer-empty">{t("tl.rtt.empty")}</div>;
  return (
    <ul id="rtt-signal-list" class="rtt-signal-list-reset">
      {signals.map((sig) => (
        <li
          key={sig.name}
          class="ui-row rtt-sig-row"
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
          <span class="trunc mono" style="flex:1">
            {sig.name}
          </span>
          <span class="muted mono">{sig.value !== null ? formatNumber(sig.value, 5) : "—"}</span>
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

export function InspectorDock({ store }: { store: TimelineStore }) {
  void store.uiRev.value;
  void store.localeTick.value;
  void store.registry.version.value;
  const tabs = store.registry.getInspectorTabs();
  const activeTab = tabs.find((tab) => tab.id === store.activeDrawer.value) ?? null;
  const mountedRef = useRef(new Set<string>());
  if (activeTab) mountedRef.current.add(activeTab.id);

  return (
    <>
      <section
        id="bottom-drawer"
        class={`ui-col${activeTab?.tall ? " drawer-tall" : ""}`}
        hidden={!activeTab}
      >
        <div class="ui-row drawer-header">
          <span class="drawer-title">{t("tl.inspector.title")}</span>
          <span class="spacer" />
          <button
            type="button"
            id="drawer-close"
            class="mini-btn icon-only-mini"
            title={t("tl.inspector.close")}
            onClick={() => store.closeDrawer()}
          >
            <KitIcon path={KIT_ICONS.close} size={13} class="icon" strokeWidth={1.5} />
          </button>
        </div>
        {tabs.map((tab) => {
          const isOpen = activeTab?.id === tab.id;
          const keepAlive = tab.id === "fft" || Boolean(tab.pluginId);
          if (!isOpen && !(keepAlive && mountedRef.current.has(tab.id))) return null;
          const cls =
            tab.id === "fft"
              ? "drawer-pane fft-drawer-pane"
              : tab.pluginId
                ? "drawer-pane plugin-drawer-pane"
                : "drawer-pane";
          return (
            <div
              key={tab.id}
              id={tab.pluginId ? undefined : `drawer-${tab.id}`}
              class={cls}
              hidden={!isOpen}
            >
              {tab.render()}
            </div>
          );
        })}
      </section>

      <div id="inspector-tab-bar" class="ui-row inspector-tab-bar">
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
