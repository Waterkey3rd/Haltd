/**
 * Single owner of the Timeline `#bottom-drawer` visibility, height mode, and
 * active tab state across native panes (`rtt`, `cursors`, `derived`) and
 * docked plugin UI tabs.
 */

export type BuiltinDrawerTab = "rtt" | "cursors" | "derived" | "fft";

export interface DrawerControllerDeps {
  onNativeOpened(tab: BuiltinDrawerTab): void;
  onPluginActiveChanged(pluginId: string | null): void;
  onLayoutChanged(): void;
}

export interface DrawerController {
  toggleNative(tab: BuiltinDrawerTab): void;
  openNative(tab: BuiltinDrawerTab): void;
  togglePlugin(pluginId: string): void;
  close(): void;
  activeNative(): BuiltinDrawerTab | null;
}

const NATIVE_TABS: readonly { tab: BuiltinDrawerTab; paneId: string; btnId: string }[] = [
  { tab: "rtt", paneId: "drawer-rtt", btnId: "tab-rtt" },
  { tab: "cursors", paneId: "drawer-cursors", btnId: "tab-cursors" },
  { tab: "derived", paneId: "drawer-derived", btnId: "tab-derived" },
  { tab: "fft", paneId: "drawer-fft", btnId: "tab-fft" },
];

export function createDrawerController(deps: DrawerControllerDeps): DrawerController {
  let currentNative: BuiltinDrawerTab | null = null;
  let currentPlugin: string | null = null;

  const drawer = () => document.getElementById("bottom-drawer");
  const pluginPane = () => document.getElementById("drawer-plugin-host");

  function applyState(nextNative: BuiltinDrawerTab | null, nextPlugin: string | null): void {
    const el = drawer();
    if (!el) return;
    currentNative = nextNative;
    currentPlugin = nextPlugin;
    const isOpen = nextNative !== null || nextPlugin !== null;
    el.hidden = !isOpen;
    el.classList.toggle(
      "drawer-tall",
      nextNative === "derived" || nextNative === "fft" || nextPlugin !== null,
    );

    for (const { tab, paneId, btnId } of NATIVE_TABS) {
      const pane = document.getElementById(paneId);
      if (pane) pane.hidden = nextNative !== tab;
      document.getElementById(btnId)?.setAttribute("aria-pressed", String(nextNative === tab));
    }
    const pPane = pluginPane();
    if (pPane && nextPlugin === null) {
      pPane.hidden = true;
    }
    deps.onPluginActiveChanged(nextPlugin);
    if (nextNative !== null) {
      deps.onNativeOpened(nextNative);
    }
    deps.onLayoutChanged();
  }

  return {
    toggleNative(tab) {
      const el = drawer();
      const closing = Boolean(el && !el.hidden && currentNative === tab);
      applyState(closing ? null : tab, null);
    },
    openNative(tab) {
      applyState(tab, null);
    },
    togglePlugin(pluginId) {
      const el = drawer();
      const closing = Boolean(el && !el.hidden && currentPlugin === pluginId);
      applyState(null, closing ? null : pluginId);
    },
    close() {
      applyState(null, null);
    },
    activeNative() {
      return currentNative;
    },
  };
}
