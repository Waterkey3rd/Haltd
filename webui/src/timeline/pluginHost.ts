/**
 * Barrel re-export for the Timeline plugin sandbox layer.
 */

export {
  attachPluginIframeBridge,
  buildHostContextSnapshot,
  type HostContextReason,
  type HostContextSnapshot,
  offlineSpectrum,
  type PluginHostActions,
} from "./plugins/bridge";
export {
  isPluginRpcAllowed,
  type PluginUiEntry,
  type PluginUiSlot,
} from "./plugins/permissions";
