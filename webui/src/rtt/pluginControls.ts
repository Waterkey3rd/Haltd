/**
 * Inline channel parser switcher for the unified RTT + External Streams (UART/CAN) console.
 * Re-exports the shared `openPluginsManagerModal` from `../shared/pluginsManager`.
 */

import type { Client } from "../client";
import { getLocale, t } from "../i18n";
import { openPluginsManagerModal } from "../shared/pluginsManager";
import {
  findLiveOperatorForChannel,
  isByteStreamOperator,
  type LiveOperatorSummary,
  type PluginSummaryInfo,
} from "./streamParsers";

export { openPluginsManagerModal };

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
      new Option(t("rtt.parser.builtin"), ""),
      ...parsers.map((p) => {
        const suffix = p.trusted ? "" : t("rtt.parser.untrusted");
        return new Option(`${p.name} (${p.id})${suffix}`, p.id);
      }),
    ];
    selectEl.replaceChildren(...opts);
    selectEl.value = attached ? attached.pluginId : "";
  }

  selectEl.disabled = state.selectedChannel === null;
  applyBtn.disabled = state.selectedChannel === null;
  applyBtn.textContent = attached ? t("rtt.parser.switchDetach") : t("rtt.parser.mount");

  if (attached) {
    statusEl.textContent = t("rtt.parser.active", {
      pluginId: attached.pluginId,
      batches: attached.batchesProcessed,
    });
    statusEl.className = "rtt-parser-status is-active mono";
  } else {
    statusEl.textContent = t("rtt.parser.direct");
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
      t("rtt.parser.confirmTrust", {
        name: plugin.name,
        id: plugin.id,
        digest: plugin.trustDigest.slice(0, 16),
      }),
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
