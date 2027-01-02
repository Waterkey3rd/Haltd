const disabled = new Map<string, boolean>();
const key = (id: string) => `haltd.pluginUi.${id}`;

export function isPluginUiEnabled(id: string): boolean {
  if (disabled.has(id)) return !disabled.get(id);
  try {
    return localStorage.getItem(key(id)) !== "off";
  } catch {
    return true;
  }
}

export function setPluginUiEnabled(id: string, enabled: boolean): void {
  disabled.set(id, !enabled);
  try {
    if (enabled) localStorage.removeItem(key(id));
    else localStorage.setItem(key(id), "off");
  } catch {
    // Retain the choice for this workbench session.
  }
}
