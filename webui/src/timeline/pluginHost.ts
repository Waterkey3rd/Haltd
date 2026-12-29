/**
 * Thin facade re-exporting sandboxed plugin UI permissions, bridge, dialog
 * launcher, and docked drawer host from `./plugins/*`.
 */

export {
  attachPluginIframeBridge,
  buildHostContextSnapshot,
  type HostContextReason,
  type HostContextSeries,
  type HostContextSnapshot,
  offlineSpectrum,
  openSandboxedPluginDialog,
  type PluginHostActions,
  readHostThemeCssVars,
} from "./plugins/bridge";
export { PluginDrawerHost } from "./plugins/drawerHost";
export {
  isPluginRpcAllowed,
  type PluginUiEntry,
  type PluginUiSlot,
  READ_ONLY_UI_RPCS,
} from "./plugins/permissions";
