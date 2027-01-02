/**
 * Registers built-in Timeline Inspector tabs (RTT, Cursors, Derived, FFT) and
 * mirrors discovered external `slot: "drawer"` and `slot: "panel"` plugins into
 * the unified `UiExtensionRegistry`.
 */

import { effect } from "@preact/signals";
import { lazy, Suspense } from "preact/compat";
import { t } from "../../i18n";
import { operator } from "../../operator";
import { CursorInspectorPane } from "../cursorInspector";
import { DerivedDrawerPane, derivedOverlayCount } from "../derivedDrawer";
import { FftDockPane } from "../FftDockPane";
import type { TimelineStore } from "../store";
import { PluginIframeFrame, RttDrawerPane } from "../ui/InspectorDock";
import { registerApprovals } from "./approvals";
import { registerLiveWatch } from "./liveWatch";
import { registerSvd } from "./svd";

const CodeView = lazy(() => import("./CodeView"));
export function registerBuiltinAndPluginExtensions(store: TimelineStore): () => void {
  const disposeSvd = registerSvd(store);
  const disposeApprovals = registerApprovals(store);
  const disposeWatch = registerLiveWatch(store);
  const disposeBuiltin = store.registry.registerExtension({
    id: "haltd.builtin.inspector",
    inspectorTabs: [
      {
        id: "rtt",
        order: 10,
        title: () => "RTT",
        tooltip: () => t("tl.axis.rttTitle"),
        badge: () => store.state.rttSignals.length,
        render: () => <RttDrawerPane store={store} />,
      },
      {
        id: "disassembly",
        order: 17,
        tall: true,
        title: () => t("asm.title"),
        when: () => store.decoderEnabled.value,
        render: () =>
          operator.value ? (
            <Suspense fallback={null}>
              <CodeView
                client={store.client}
                binding={operator.value}
                key={`${operator.value.sessionId}:${operator.value.generation}`}
              />
            </Suspense>
          ) : (
            <div class="drawer-empty">{t("op.help")}</div>
          ),
      },
      {
        id: "cursors",
        order: 20,
        title: () => t("tl.axis.cursors"),
        tooltip: () => t("tl.axis.cursorsTitle"),
        render: () => <CursorInspectorPane store={store} />,
      },
      {
        id: "derived",
        order: 30,
        tall: true,
        title: () => t("tl.axis.derived"),
        tooltip: () => t("tl.axis.derivedTitle"),
        badge: () => derivedOverlayCount(store.state),
        render: () => <DerivedDrawerPane store={store} />,
      },
      {
        id: "fft",
        order: 40,
        tall: true,
        title: () => t("tl.axis.fft"),
        tooltip: () => t("tl.axis.fftTitle"),
        when: () => store.fftEnabled.value,
        render: () => <FftDockPane store={store} open={store.activeDrawer.value === "fft"} />,
      },
    ],
  });

  const disposeExternalSync = effect(() => {
    const panels = store.pluginPanels.value;
    const drawerTabs = panels
      .filter((p) => p.slot === "drawer")
      .map((panel, idx) => ({
        id: `plugin:${panel.id}`,
        pluginId: panel.id,
        order: 100 + idx,
        tall: true,
        title: () => panel.title,
        tooltip: () => `${panel.title} (${panel.id})`,
        render: () => (
          <PluginIframeFrame
            store={store}
            panel={panel}
            active={store.activeDrawer.value === `plugin:${panel.id}`}
          />
        ),
      }));

    const panelSurfaces = panels
      .filter((p) => p.slot === "panel")
      .map((panel, idx) => ({
        id: `plugin:${panel.id}`,
        pluginId: panel.id,
        order: 100 + idx,
        title: () => panel.title,
        render: ({ active }: { compact: boolean; active: boolean }) => (
          <PluginIframeFrame
            store={store}
            panel={panel}
            className="plugin-panel-iframe"
            active={active}
          />
        ),
      }));

    store.registry.registerExtension({
      id: "haltd.external.iframe-slots",
      inspectorTabs: drawerTabs,
      surfaces: panelSurfaces,
    });
  });

  return () => {
    disposeExternalSync();
    disposeWatch();
    disposeApprovals();
    disposeSvd();
    disposeBuiltin();
    store.registry.unregisterExtension("haltd.external.iframe-slots");
  };
}
