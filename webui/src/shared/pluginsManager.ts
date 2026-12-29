/**
 * Shared Plugins Manager modal used across both `/timeline` and `/rtt`.
 *
 * Lets users inspect search directories, scan extra directories, configure
 * declarative `configSchema` parameters (e.g. UART serial port & baud rate),
 * confirm workspace plugin trust digests, and enable/disable sources, tools,
 * and built-in UI plugins (such as the docked FFT spectrum analyzer).
 */

import type { Client } from "../client";
import { getLocale } from "../i18n";
import type {
  LiveOperatorSummary,
  PluginConfigFieldInfo,
  PluginSummaryInfo,
} from "../rtt/streamParsers";

function loc(en: string, zh: string): string {
  return getLocale() === "zh-CN" ? zh : en;
}

function localizedFieldLabel(f: PluginConfigFieldInfo): string {
  const key = f.key.toLowerCase();
  if (key === "port") return loc("Serial Port", "串口设备");
  if (key === "baud") return loc("Baud Rate", "波特率");
  if (key === "name") return loc("Stream Name", "通道名称");
  return f.label || f.key;
}

function pluginRoleHint(p: PluginSummaryInfo): string {
  if (p.id === "haltd.builtin.fft") {
    return loc(
      "Timeline bottom drawer (works on HSS / Poll / RTT / External signals)",
      "Timeline 底部抽屉（支持 HSS / Poll / RTT / 外部信号）",
    );
  }
  if (p.role === "operator") {
    return loc("Mount from /rtt channel bar", "在 /rtt 通道栏挂载");
  }
  if (p.role === "source") {
    return loc("Live external source", "实时外部数据源");
  }
  if (p.role === "tool") {
    return loc("Controlled hardware tool", "受控硬件工具");
  }
  return p.uiUrl ? loc("Custom UI panel", "自定义 UI 面板") : loc("Passive pack", "静态配置包");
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
  title.textContent = loc("Haltd Plugins & Sources", "Haltd 插件与数据源管理");
  const closeBtn = document.createElement("button");
  closeBtn.type = "button";
  closeBtn.className = "mini-btn";
  closeBtn.textContent = loc("Close", "关闭");
  closeBtn.onclick = () => dialog.close();
  header.append(title, closeBtn);

  const dirBar = document.createElement("form");
  dirBar.className = "haltd-plugins-dirbar";
  const dirInput = document.createElement("input");
  dirInput.type = "text";
  dirInput.placeholder = loc(
    "Add plugin directory (absolute path or ~/…)",
    "添加插件目录（建议绝对路径或 ~/…）",
  );
  const scanBtn = document.createElement("button");
  scanBtn.type = "submit";
  scanBtn.className = "mini-btn";
  scanBtn.textContent = loc("Scan Dir", "扫描目录");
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
        dirsHint.textContent = `${loc("Search paths", "搜索目录")}: ${reply.searchDirs.join(" · ")}`;
      }
      listWrap.replaceChildren();
      if (!reply.plugins || reply.plugins.length === 0) {
        const empty = document.createElement("div");
        empty.className = "haltd-plugins-empty";
        empty.textContent = loc("No plugins discovered.", "未发现任何插件。");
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
          const detail = p.runState.lastError || loc("process exited", "进程异常退出");
          errLine.textContent = `${loc("Crashed", "启动失败 / 已崩溃")}: ${detail}`;
          info.append(errLine);
        } else if (p.runState?.state === "running") {
          const okLine = document.createElement("div");
          okLine.className = "haltd-plugin-ok";
          okLine.textContent = loc("Running", "运行中");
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
                  loc(
                    `Trust workspace plugin ${p.id}?\n${p.dir}\nDigest: ${p.trustDigest}`,
                    `确认信任工作区插件 ${p.id}？\n${p.dir}\n摘要 ${p.trustDigest}`,
                  ),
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
            applyBtn.textContent = loc("Apply", "应用重启");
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
          btn.textContent = isRunning ? loc("Disable", "停用") : loc("Enable", "启用");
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
