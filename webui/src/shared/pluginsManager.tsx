/**
 * Declarative Preact Plugins & Sources Manager modal shared across the SPA Workbench.
 */

import { useCallback, useEffect, useState } from "preact/hooks";
import type { Client } from "../client";
import { t } from "../i18n";
import type {
  LiveOperatorSummary,
  PluginConfigFieldInfo,
  PluginSummaryInfo,
} from "../rtt/streamParsers";
import { errMsg, openDialog } from "../timeline/analysis/modalKit";
import { isPluginUiEnabled, setPluginUiEnabled } from "../timeline/plugins/localUiState";

const FIELD_KEYS: Record<string, Parameters<typeof t>[0]> = {
  port: "plugins.field.port",
  baud: "plugins.field.baud",
  name: "plugins.field.name",
};
const fieldLabel = (f: PluginConfigFieldInfo) =>
  FIELD_KEYS[f.key.toLowerCase()] ? t(FIELD_KEYS[f.key.toLowerCase()]) : f.label || f.key;

const roleHint = (p: PluginSummaryInfo) =>
  t(
    p.id === "haltd.builtin.fft"
      ? "plugins.hint.fft"
      : p.role === "decoder"
        ? "plugins.hint.decoder"
        : p.role === "operator"
          ? "plugins.hint.operator"
          : p.role === "source"
            ? "plugins.hint.source"
            : p.role === "tool"
              ? "plugins.hint.tool"
              : p.uiUrl
                ? "plugins.hint.uiPanel"
                : "plugins.hint.pack",
  );

function PluginsManagerView({
  client,
  workspace,
  onChanged,
  onClose,
}: {
  client: Client;
  workspace: string | null;
  onChanged: () => Promise<void>;
  onClose: () => void;
}) {
  const [dirInput, setDirInput] = useState("");
  const [searchDirs, setSearchDirs] = useState<string[]>([]);
  const [plugins, setPlugins] = useState<PluginSummaryInfo[]>([]);
  const [drafts, setDrafts] = useState<Record<string, Record<string, string>>>({});
  const [statusLine, setStatusLine] = useState("");

  const fetchList = useCallback(
    async (extraDir?: string) => {
      try {
        const rep = await client.call<{
          plugins: PluginSummaryInfo[];
          liveOperators: LiveOperatorSummary[];
          searchDirs?: string[];
        }>("plugin.list", {
          ...(workspace ? { workspace } : {}),
          ...(extraDir ? { dir: extraDir } : {}),
        });
        setStatusLine("");
        if (rep.searchDirs) setSearchDirs(rep.searchDirs);
        setPlugins(rep.plugins ?? []);
      } catch (err) {
        setStatusLine(errMsg(err));
      }
    },
    [client, workspace],
  );

  useEffect(() => {
    void fetchList();
    const timer = window.setInterval(() => void fetchList(), 1500);
    return () => window.clearInterval(timer);
  }, [fetchList]);

  const setField = (id: string, key: string, val: string) =>
    setDrafts((prev) => ({ ...prev, [id]: { ...(prev[id] ?? {}), [key]: val } }));

  const enablePlugin = async (p: PluginSummaryInfo) => {
    let trust = false;
    if (!p.trusted) {
      if (
        !window.confirm(t("plugins.confirmTrust", { id: p.id, dir: p.dir, digest: p.trustDigest }))
      )
        return;
      trust = true;
    }
    const config: Record<string, string> = {};
    for (const f of p.configSchema ?? []) {
      const val = (drafts[p.id]?.[f.key] ?? p.activeConfig?.[f.key] ?? f.default ?? "").trim();
      if (val) config[f.key] = val;
    }
    await client.call("plugin.enable", {
      id: p.id,
      trust,
      ...(trust ? { trustDigest: p.trustDigest } : {}),
      ...(Object.keys(config).length ? { config } : {}),
      ...(workspace ? { workspace } : {}),
    });
  };

  const runToggle = (op: Promise<unknown>) =>
    void op
      .then(async () => {
        setStatusLine("");
        await onChanged();
        await fetchList();
      })
      .catch((err) => setStatusLine(errMsg(err)));

  return (
    <>
      <header class="ui-row" style="justify-content:space-between;margin-bottom:10px">
        <h3 style="margin:0;font-size:14px">{t("plugins.title")}</h3>
        <button type="button" class="mini-btn" onClick={onClose}>
          {t("common.close")}
        </button>
      </header>

      <form
        class="ui-row haltd-plugins-dirbar"
        onSubmit={(e) => {
          e.preventDefault();
          const val = dirInput.trim();
          if (!val) return;
          setDirInput("");
          void fetchList(val).then(onChanged);
        }}
      >
        <input
          type="text"
          placeholder={t("plugins.dirPlaceholder")}
          value={dirInput}
          onInput={(e) => setDirInput((e.target as HTMLInputElement).value)}
        />
        <button type="submit" class="mini-btn">
          {t("plugins.scanDir")}
        </button>
      </form>

      {searchDirs.length > 0 && (
        <div class="muted mono" style="font-size:10.5px;margin-bottom:8px;word-break:break-all">
          {t("plugins.searchPaths")}: {searchDirs.join(" · ")}
        </div>
      )}

      <div class="ui-col" style="gap:6px;max-height:52vh;overflow-y:auto">
        {plugins.length === 0 ? (
          <div class="muted" style="padding:10px;font-size:11.5px">
            {t("plugins.empty")}
          </div>
        ) : (
          plugins.map((p) => {
            const schema = p.configSchema ?? [];
            const localUi =
              p.role === "pack" && p.origin !== "builtin" && Boolean(p.uiExtensionUrl);
            const canToggle =
              localUi ||
              p.role === "decoder" ||
              p.role === "source" ||
              p.role === "tool" ||
              p.origin === "builtin" ||
              (p.role === "pack" && Boolean(p.uiTitle) && !p.trusted);
            const running = localUi
              ? isPluginUiEnabled(p.id)
              : p.role === "decoder" || p.origin === "builtin"
                ? p.enabled
                : p.runState.state === "running";
            return (
              <div key={p.id} class="ui-row haltd-plugin-row">
                <div style="min-width:0;flex:1">
                  <div class="ui-row" style="font-weight:600">
                    {p.name}
                    <span class="ui-pill muted" style="font-size:10px;font-weight:500">
                      {p.role} · {p.origin}
                    </span>
                  </div>
                  <div class="trunc muted mono" style="font-size:11px">
                    {p.id} v{p.version}
                    {p.description && ` — ${p.description}`}
                  </div>
                  <div style="font-size:11px;color:var(--accent);margin-top:2px">{roleHint(p)}</div>
                  {p.runState?.state === "crashed" ? (
                    <div
                      class="mono"
                      style="font-size:11px;color:var(--danger);margin-top:3px;white-space:pre-wrap"
                    >
                      {t("plugins.crashed")}: {p.runState.lastError || t("plugins.processExited")}
                    </div>
                  ) : p.runState?.state === "running" ? (
                    <div style="font-size:11px;color:var(--success);margin-top:2px">
                      {t("plugins.running")}
                    </div>
                  ) : null}

                  {schema.length > 0 && (
                    <div class="ui-row" style="flex-wrap:wrap;gap:8px;margin-top:6px">
                      {schema.map((f) => {
                        const val =
                          drafts[p.id]?.[f.key] ?? p.activeConfig?.[f.key] ?? f.default ?? "";
                        const opts =
                          f.type === "select" && f.options.length > 0
                            ? f.options.includes(val)
                              ? f.options
                              : [val, ...f.options].filter(Boolean)
                            : null;
                        const id = `plug-cfg-${p.id}-${f.key}`;
                        return (
                          <label
                            key={f.key}
                            htmlFor={id}
                            class="ui-row"
                            style="gap:4px;font-size:11px"
                          >
                            <span class="muted" style="white-space:nowrap">
                              {fieldLabel(f)}
                            </span>
                            {opts ? (
                              <select
                                id={id}
                                class="haltd-cfg-input mono"
                                value={val}
                                onChange={(e) =>
                                  setField(p.id, f.key, (e.target as HTMLSelectElement).value)
                                }
                              >
                                {opts.map((opt) => (
                                  <option key={opt} value={opt}>
                                    {opt}
                                  </option>
                                ))}
                              </select>
                            ) : f.type === "number" ? (
                              <input
                                id={id}
                                type="number"
                                class="haltd-cfg-input mono"
                                value={val}
                                onInput={(e) =>
                                  setField(p.id, f.key, (e.target as HTMLInputElement).value)
                                }
                              />
                            ) : (
                              <input
                                id={id}
                                type="text"
                                class="haltd-cfg-input mono"
                                value={val}
                                onInput={(e) =>
                                  setField(p.id, f.key, (e.target as HTMLInputElement).value)
                                }
                              />
                            )}
                          </label>
                        );
                      })}
                    </div>
                  )}
                </div>

                {canToggle && (
                  <div class="ui-row" style="gap:5px;flex-shrink:0">
                    {running && schema.length > 0 && (
                      <button
                        type="button"
                        class="mini-btn"
                        onClick={() => runToggle(enablePlugin(p))}
                      >
                        {t("plugins.apply")}
                      </button>
                    )}
                    <button
                      type="button"
                      class="mini-btn"
                      onClick={() => {
                        if (localUi) {
                          setPluginUiEnabled(p.id, !running);
                          runToggle(Promise.resolve());
                        } else {
                          runToggle(
                            running ? client.call("plugin.disable", { id: p.id }) : enablePlugin(p),
                          );
                        }
                      }}
                    >
                      {t(running ? "plugins.disable" : "plugins.enable")}
                    </button>
                  </div>
                )}
              </div>
            );
          })
        )}
      </div>

      {statusLine && (
        <div style="margin-top:8px;font-size:11.5px;color:var(--danger)">{statusLine}</div>
      )}
    </>
  );
}

export function openPluginsManagerModal(
  client: Client,
  workspace: string | null,
  onChanged: () => Promise<void>,
): void {
  openDialog("haltd-plugins-dialog", (_d, close) => (
    <PluginsManagerView
      client={client}
      workspace={workspace}
      onChanged={onChanged}
      onClose={close}
    />
  ));
}
