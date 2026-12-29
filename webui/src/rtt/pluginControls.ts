/**
 * Inline channel parser switcher for the unified RTT + External Streams (UART/CAN) console.
 * Re-exports the shared `openPluginsManagerModal` from `../shared/pluginsManager`.
 */

import type { Client } from "../client";
import { getLocale } from "../i18n";
import { openPluginsManagerModal } from "../shared/pluginsManager";
import {
  findLiveOperatorForChannel,
  isByteStreamOperator,
  type LiveOperatorSummary,
  type PluginSummaryInfo,
} from "./streamParsers";

export { openPluginsManagerModal };

function loc(en: string, zh: string): string {
  return getLocale() === "zh-CN" ? zh : en;
}

export interface ParserBarState {
  selectedChannel: number | null;
  plugins: readonly PluginSummaryInfo[];
  liveOperators: readonly LiveOperatorSummary[];
  workspace: string | null;
}

export function syncParserSelector(
  selectEl: HTMLSelectElement,
  statusEl: HTMLElement,
  applyBtn: HTMLButtonElement,
  state: ParserBarState,
): void {
  const parsers = state.plugins.filter(isByteStreamOperator);
  const attached =
    state.selectedChannel !== null
      ? findLiveOperatorForChannel(state.liveOperators, state.selectedChannel)
      : null;

  const sig = `${getLocale()}|${parsers.map((p) => `${p.id}:${p.trusted}`).join("|")}|${attached?.pluginId ?? ""}`;
  if (selectEl.dataset.sig !== sig) {
    selectEl.dataset.sig = sig;
    const opts: HTMLOptionElement[] = [
      new Option(loc("Built-in Text / Raw", "内置文本 / 原始预览"), ""),
      ...parsers.map((p) => {
        const suffix = p.trusted ? "" : loc(" [untrusted]", " [未信任]");
        return new Option(`${p.name} (${p.id})${suffix}`, p.id);
      }),
    ];
    selectEl.replaceChildren(...opts);
    selectEl.value = attached ? attached.pluginId : "";
  }

  selectEl.disabled = state.selectedChannel === null;
  applyBtn.disabled = state.selectedChannel === null;
  applyBtn.textContent = attached
    ? loc("Switch / Detach", "切换 / 卸载")
    : loc("Mount Parser", "挂载解析器");

  if (attached) {
    statusEl.textContent = loc(
      `Active: ${attached.pluginId} (${attached.batchesProcessed} batches)`,
      `已挂载: ${attached.pluginId} (${attached.batchesProcessed} 批)`,
    );
    statusEl.className = "rtt-parser-status is-active mono";
  } else {
    statusEl.textContent = loc("Direct raw / text stream", "直通原始 / 文本流");
    statusEl.className = "rtt-parser-status mono";
  }
}

export async function applyChannelParserSelection(
  client: Client,
  channel: number,
  selectedPluginId: string,
  plugins: readonly PluginSummaryInfo[],
  liveOperators: readonly LiveOperatorSummary[],
  workspace: string | null,
): Promise<string | null> {
  const existing = findLiveOperatorForChannel(liveOperators, channel);
  if (existing) {
    await client.call("plugin.detachLive", { operatorId: existing.operatorId });
  }
  if (!selectedPluginId) {
    return null;
  }
  const plugin = plugins.find((p) => p.id === selectedPluginId);
  let trust = false;
  if (plugin && !plugin.trusted) {
    const ok = window.confirm(
      loc(
        `Trust and run workspace plugin "${plugin.name}" (${plugin.id})?\nDigest: ${plugin.trustDigest.slice(0, 16)}…`,
        `确认信任并运行工作区插件「${plugin.name}」(${plugin.id})？\n摘要: ${plugin.trustDigest.slice(0, 16)}…`,
      ),
    );
    if (!ok) return null;
    trust = true;
  }
  const res = await client.call<LiveOperatorSummary>("plugin.attachLive", {
    pluginId: selectedPluginId,
    channel,
    fromStart: true,
    trust,
    ...(trust ? { trustDigest: plugin?.trustDigest } : {}),
    ...(workspace ? { workspace } : {}),
  });
  return res.operatorId;
}
