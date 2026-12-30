/**
 * Unified Single-Page Workbench Preact Root (`<WorkbenchApp>`).
 * Owns `<TopBar>`, `<TrackWorkspace>`, `<AltSurfaces>`, `<StatusFooter>`,
 * popovers, command palette, context menu, and plugin modal dialog in ONE tree.
 */

import { useEffect } from "preact/hooks";
import { getLocale, t } from "../../i18n";
import { FloatingMenu } from "../../kit/ui";
import { CommandPaletteModal } from "../commandPalette";
import { registerBuiltinAndPluginExtensions } from "../extensions/builtinExtensions";
import type { TimelineStore } from "../store";
import { AltSurfaces } from "./AltSurfaces";
import { PluginDialogModal } from "./InspectorDock";
import { StatusFooter } from "./StatusFooter";
import { TopBar } from "./TopBar";
import { TopPopovers } from "./TopPopovers";
import { TrackWorkspace } from "./TrackWorkspace";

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

  return (
    <>
      {!store.minimalNonTimeline && <TopBar store={store} />}
      <div id="workbench-stage" class="workbench-stage">
        {!store.minimalNonTimeline && <TrackWorkspace store={store} />}
        <AltSurfaces store={store} />
      </div>
      {!store.minimalNonTimeline && <StatusFooter store={store} />}
      {!store.minimalNonTimeline && <TopPopovers store={store} />}
      {!store.minimalNonTimeline && <CommandPaletteModal store={store} />}
      {!store.minimalNonTimeline && (
        <FloatingMenu
          menu={contextMenu}
          onClose={() => {
            store.contextMenu.value = null;
          }}
        />
      )}
      {!store.minimalNonTimeline && <PluginDialogModal store={store} />}
    </>
  );
}
