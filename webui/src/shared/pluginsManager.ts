/**
 * Shared Plugins Manager modal used across both `/timeline` and `/rtt`.
 *
 * Lets users inspect search directories, scan extra directories, configure
 * declarative `configSchema` parameters (e.g. UART serial port & baud rate),
 * confirm workspace plugin trust digests, and enable/disable sources, tools,
 * and built-in UI plugins (such as the docked FFT spectrum analyzer).
 */

import type { Client } from "../client";
import { t } from "../i18n";
import type {
  LiveOperatorSummary,
  PluginConfigFieldInfo,
  PluginSummaryInfo,
} from "../rtt/streamParsers";

function localizedFieldLabel(f: PluginConfigFieldInfo): string {
  const key = f.key.toLowerCase();
  if (key === "port") return t("plugins.field.port");
  if (key === "baud") return t("plugins.field.baud");
  if (key === "name") return t("plugins.field.name");
  return f.label || f.key;
}

function pluginRoleHint(p: PluginSummaryInfo): string {
  if (p.id === "haltd.builtin.fft") {
    return t("plugins.hint.fft");
  }
  if (p.role === "operator") {
    return t("plugins.hint.operator");
  }
  if (p.role === "source") {
    return t("plugins.hint.source");
  }
  if (p.role === "tool") {
    return t("plugins.hint.tool");
  }
  return p.uiUrl ? t("plugins.hint.uiPanel") : t("plugins.hint.pack");
}

function buildConfigEditor(p: PluginSummaryInfo): {
  container: HTMLElement | null;
  readConfig: () => Record<string, string>;
} {
  const schema = p.configSchema ?? [];
  if (schema.length === 0) {
    return { container: null, readConfig: () => ({}) };
  }
  const wrap = document.createElement("div");
  wrap.className = "haltd-plugin-config";
  const controls = new Map<string, HTMLInputElement | HTMLSelectElement>();

  for (const field of schema) {
    const item = document.createElement("label");
    item.className = "haltd-cfg-field";
    const lbl = document.createElement("span");
    lbl.className = "haltd-cfg-label";
    lbl.textContent = localizedFieldLabel(field);

    const currentVal = p.activeConfig?.[field.key] ?? field.default ?? "";
    let input: HTMLInputElement | HTMLSelectElement;
    if (field.type === "select" && field.options.length > 0) {
      const sel = document.createElement("select");
      sel.className = "haltd-cfg-input mono";
      const opts = field.options.includes(currentVal)
        ? field.options
        : [currentVal, ...field.options].filter(Boolean);
      for (const opt of opts) {
        sel.append(new Option(opt, opt));
      }
      sel.value = currentVal;
      input = sel;
    } else {
      const inp = document.createElement("input");
      inp.type = field.type === "number" ? "number" : "text";
      inp.className = "haltd-cfg-input mono";
      inp.value = currentVal;
      input = inp;
    }
    controls.set(field.key, input);
    item.append(lbl, input);
    wrap.append(item);
  }

  return {
    container: wrap,
    readConfig: () => {
      const out: Record<string, string> = {};
      for (const [k, el] of controls) {
        const val = el.value.trim();
        if (val) out[k] = val;
      }
      return out;
    },
  };
}

/** Open the interactive Plugins Manager modal (discover dirs, config, trust, enable/disable). */
export function openPluginsManagerModal(
  client: Client,
  workspace: string | null,
  onChanged: () => Promise<void>,
): void {
  const dialog = document.createElement("dialog");
  dialog.className = "haltd-plugins-dialog";

  const header = document.createElement("header");
  header.className = "haltd-plugins-header";
  const title = document.createElement("h3");
  title.textContent = t("plugins.title");
  const closeBtn = document.createElement("button");
  closeBtn.type = "button";
  closeBtn.className = "mini-btn";
  closeBtn.textContent = t("common.close");
  closeBtn.onclick = () => dialog.close();
  header.append(title, closeBtn);

  const dirBar = document.createElement("form");
  dirBar.className = "haltd-plugins-dirbar";
  const dirInput = document.createElement("input");
  dirInput.type = "text";
  dirInput.placeholder = t("plugins.dirPlaceholder");
  const scanBtn = document.createElement("button");
  scanBtn.type = "submit";
  scanBtn.className = "mini-btn";
  scanBtn.textContent = t("plugins.scanDir");
  dirBar.append(dirInput, scanBtn);

  const dirsHint = document.createElement("div");
  dirsHint.className = "haltd-plugins-dirs mono";

  const listWrap = document.createElement("div");
  listWrap.className = "haltd-plugins-list";
  const statusLine = document.createElement("div");
  statusLine.className = "haltd-plugins-msg";

  const renderList = async (extraDir?: string) => {
    try {
      const params: Record<string, unknown> = {};
      if (workspace) params.workspace = workspace;
      if (extraDir) params.dir = extraDir;
      const reply = await client.call<{
        plugins: PluginSummaryInfo[];
        liveOperators: LiveOperatorSummary[];
        searchDirs?: string[];
      }>("plugin.list", params);
      statusLine.textContent = "";
      if (reply.searchDirs && reply.searchDirs.length > 0) {
        dirsHint.textContent = `${t("plugins.searchPaths")}: ${reply.searchDirs.join(" · ")}`;
      }
      listWrap.replaceChildren();
      if (!reply.plugins || reply.plugins.length === 0) {
        const empty = document.createElement("div");
        empty.className = "haltd-plugins-empty";
        empty.textContent = t("plugins.empty");
        listWrap.append(empty);
        return;
      }
      for (const p of reply.plugins) {
        const row = document.createElement("div");
        row.className = "haltd-plugin-row";

        const info = document.createElement("div");
        info.className = "haltd-plugin-info";
        const heading = document.createElement("div");
        heading.className = "haltd-plugin-name";
        heading.textContent = `${p.name} `;
        const badge = document.createElement("span");
        badge.className = `haltd-role-badge role-${p.role}`;
        badge.textContent = `${p.role} · ${p.origin}`;
        heading.append(badge);
        const sub = document.createElement("div");
        sub.className = "haltd-plugin-sub mono";
        sub.textContent = `${p.id} v${p.version}${p.description ? ` — ${p.description}` : ""}`;
        const hintLine = document.createElement("div");
        hintLine.className = "haltd-plugin-hint";
        hintLine.textContent = pluginRoleHint(p);
        info.append(heading, sub, hintLine);

        if (p.runState?.state === "crashed") {
          const errLine = document.createElement("div");
          errLine.className = "haltd-plugin-err mono";
          const detail = p.runState.lastError || t("plugins.processExited");
          errLine.textContent = `${t("plugins.crashed")}: ${detail}`;
          info.append(errLine);
        } else if (p.runState?.state === "running") {
          const okLine = document.createElement("div");
          okLine.className = "haltd-plugin-ok";
          okLine.textContent = t("plugins.running");
          info.append(okLine);
        }

        const cfgEditor = buildConfigEditor(p);
        if (cfgEditor.container) {
          info.append(cfgEditor.container);
        }

        const actions = document.createElement("div");
        actions.className = "haltd-plugin-actions";
        if (
          p.role === "source" ||
          p.role === "tool" ||
          p.origin === "builtin" ||
          (p.role === "pack" && p.uiTitle && !p.trusted)
        ) {
          const isRunning = p.origin === "builtin" ? p.enabled : p.runState.state === "running";

          const enablePlugin = async () => {
            let trust = false;
            if (!p.trusted) {
              if (
                !window.confirm(
                  t("plugins.confirmTrust", {
                    id: p.id,
                    dir: p.dir,
                    digest: p.trustDigest,
                  }),
                )
              ) {
                return;
              }
              trust = true;
            }
            const config = cfgEditor.readConfig();
            await client.call("plugin.enable", {
              id: p.id,
              trust,
              ...(trust ? { trustDigest: p.trustDigest } : {}),
              ...(Object.keys(config).length > 0 ? { config } : {}),
              ...(workspace ? { workspace } : {}),
            });
          };

          if (isRunning && (p.configSchema?.length ?? 0) > 0) {
            const applyBtn = document.createElement("button");
            applyBtn.type = "button";
            applyBtn.className = "mini-btn";
            applyBtn.textContent = t("plugins.apply");
            applyBtn.onclick = async () => {
              try {
                await enablePlugin();
                statusLine.textContent = "";
                await onChanged();
                await renderList();
              } catch (err) {
                statusLine.textContent = err instanceof Error ? err.message : String(err);
              }
            };
            actions.append(applyBtn);
          }

          const btn = document.createElement("button");
          btn.type = "button";
          btn.className = "mini-btn";
          btn.textContent = isRunning ? t("plugins.disable") : t("plugins.enable");
          btn.onclick = async () => {
            try {
              if (isRunning) {
                await client.call("plugin.disable", { id: p.id });
              } else {
                await enablePlugin();
              }
              statusLine.textContent = "";
              await onChanged();
              await renderList();
            } catch (err) {
              statusLine.textContent = err instanceof Error ? err.message : String(err);
            }
          };
          actions.append(btn);
        }

        row.append(info, actions);
        listWrap.append(row);
      }
    } catch (err) {
      statusLine.textContent = err instanceof Error ? err.message : String(err);
    }
  };

  dirBar.onsubmit = (e) => {
    e.preventDefault();
    const val = dirInput.value.trim();
    if (!val) return;
    dirInput.value = "";
    void renderList(val).then(() => onChanged());
  };

  dialog.append(header, dirBar, dirsHint, listWrap, statusLine);
  let closed = false;
  const pollTimer = window.setInterval(() => {
    if (closed) return;
    // Skip auto-refresh while user is editing an input/select inside the modal.
    const active = document.activeElement;
    if (
      active &&
      dialog.contains(active) &&
      (active.tagName === "INPUT" || active.tagName === "SELECT")
    ) {
      return;
    }
    void renderList();
  }, 1200);
  dialog.onclose = () => {
    closed = true;
    window.clearInterval(pollTimer);
    dialog.remove();
  };
  document.body.append(dialog);
  dialog.showModal();
  void renderList();
}
