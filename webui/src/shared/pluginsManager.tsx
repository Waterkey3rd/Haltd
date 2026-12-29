/**
 * Declarative Preact Plugins & Sources Manager modal shared across the SPA Workbench.
 *
 * Replaces 313 lines of imperative DOM construction with reactive state so
 * background status polling never disrupts active `configSchema` form inputs.
 */

import { render } from "preact";
import { useCallback, useEffect, useState } from "preact/hooks";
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
  if (p.id === "haltd.builtin.fft") return t("plugins.hint.fft");
  if (p.role === "operator") return t("plugins.hint.operator");
  if (p.role === "source") return t("plugins.hint.source");
  if (p.role === "tool") return t("plugins.hint.tool");
  return p.uiUrl ? t("plugins.hint.uiPanel") : t("plugins.hint.pack");
}

function PluginsManagerView(props: {
  client: Client;
  workspace: string | null;
  onChanged: () => Promise<void>;
  onClose: () => void;
}) {
  const { client, workspace, onChanged, onClose } = props;
  const [dirInput, setDirInput] = useState("");
  const [searchDirs, setSearchDirs] = useState<string[]>([]);
  const [plugins, setPlugins] = useState<PluginSummaryInfo[]>([]);
  const [draftConfigs, setDraftConfigs] = useState<Record<string, Record<string, string>>>({});
  const [statusLine, setStatusLine] = useState("");

  const fetchList = useCallback(
    async (extraDir?: string) => {
      try {
        const params: Record<string, unknown> = {};
        if (workspace) params.workspace = workspace;
        if (extraDir) params.dir = extraDir;
        const reply = await client.call<{
          plugins: PluginSummaryInfo[];
          liveOperators: LiveOperatorSummary[];
          searchDirs?: string[];
        }>("plugin.list", params);
        setStatusLine("");
        if (reply.searchDirs) setSearchDirs(reply.searchDirs);
        setPlugins(reply.plugins ?? []);
      } catch (err) {
        setStatusLine(err instanceof Error ? err.message : String(err));
      }
    },
    [client, workspace],
  );

  useEffect(() => {
    void fetchList();
    const timer = window.setInterval(() => void fetchList(), 1500);
    return () => window.clearInterval(timer);
  }, [fetchList]);

  const readConfig = (p: PluginSummaryInfo): Record<string, string> => {
    const out: Record<string, string> = {};
    const draft = draftConfigs[p.id];
    for (const f of p.configSchema ?? []) {
      const val = (draft?.[f.key] ?? p.activeConfig?.[f.key] ?? f.default ?? "").trim();
      if (val) out[f.key] = val;
    }
    return out;
  };

  const setFieldVal = (pluginId: string, key: string, val: string) => {
    setDraftConfigs((prev) => ({
      ...prev,
      [pluginId]: { ...(prev[pluginId] ?? {}), [key]: val },
    }));
  };

  const enablePlugin = async (p: PluginSummaryInfo) => {
    let trust = false;
    if (!p.trusted) {
      if (
        !window.confirm(t("plugins.confirmTrust", { id: p.id, dir: p.dir, digest: p.trustDigest }))
      ) {
        return;
      }
      trust = true;
    }
    const config = readConfig(p);
    await client.call("plugin.enable", {
      id: p.id,
      trust,
      ...(trust ? { trustDigest: p.trustDigest } : {}),
      ...(Object.keys(config).length > 0 ? { config } : {}),
      ...(workspace ? { workspace } : {}),
    });
  };

  return (
    <>
      <header class="haltd-plugins-header">
        <h3>{t("plugins.title")}</h3>
        <button type="button" class="mini-btn" onClick={onClose}>
          {t("common.close")}
        </button>
      </header>

      <form
        class="haltd-plugins-dirbar"
        onSubmit={(e) => {
          e.preventDefault();
          const val = dirInput.trim();
          if (!val) return;
          setDirInput("");
          void fetchList(val).then(() => onChanged());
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

      {searchDirs.length > 0 ? (
        <div class="haltd-plugins-dirs mono">
          {t("plugins.searchPaths")}: {searchDirs.join(" · ")}
        </div>
      ) : null}

      <div class="haltd-plugins-list">
        {plugins.length === 0 ? (
          <div class="haltd-plugins-empty">{t("plugins.empty")}</div>
        ) : (
          plugins.map((p) => {
            const schema = p.configSchema ?? [];
            const canToggle =
              p.role === "source" ||
              p.role === "tool" ||
              p.origin === "builtin" ||
              (p.role === "pack" && Boolean(p.uiTitle) && !p.trusted);
            const isRunning = p.origin === "builtin" ? p.enabled : p.runState.state === "running";

            return (
              <div key={p.id} class="haltd-plugin-row">
                <div class="haltd-plugin-info">
                  <div class="haltd-plugin-name">
                    {p.name}{" "}
                    <span class={`haltd-role-badge role-${p.role}`}>
                      {p.role} · {p.origin}
                    </span>
                  </div>
                  <div class="haltd-plugin-sub mono">
                    {p.id} v{p.version}
                    {p.description ? ` — ${p.description}` : ""}
                  </div>
                  <div class="haltd-plugin-hint">{pluginRoleHint(p)}</div>

                  {p.runState?.state === "crashed" ? (
                    <div class="haltd-plugin-err mono">
                      {t("plugins.crashed")}: {p.runState.lastError || t("plugins.processExited")}
                    </div>
                  ) : p.runState?.state === "running" ? (
                    <div class="haltd-plugin-ok">{t("plugins.running")}</div>
                  ) : null}

                  {schema.length > 0 ? (
                    <div class="haltd-plugin-config">
                      {schema.map((field) => {
                        const val =
                          draftConfigs[p.id]?.[field.key] ??
                          p.activeConfig?.[field.key] ??
                          field.default ??
                          "";
                        const opts =
                          field.type === "select" && field.options.length > 0
                            ? field.options.includes(val)
                              ? field.options
                              : [val, ...field.options].filter(Boolean)
                            : null;
                        const inputId = `plug-cfg-${p.id}-${field.key}`;
                        return (
                          <label key={field.key} htmlFor={inputId} class="haltd-cfg-field">
                            <span class="haltd-cfg-label">{localizedFieldLabel(field)}</span>
                            {opts ? (
                              <select
                                id={inputId}
                                class="haltd-cfg-input mono"
                                value={val}
                                onChange={(e) =>
                                  setFieldVal(
                                    p.id,
                                    field.key,
                                    (e.target as HTMLSelectElement).value,
                                  )
                                }
                              >
                                {opts.map((opt) => (
                                  <option key={opt} value={opt}>
                                    {opt}
                                  </option>
                                ))}
                              </select>
                            ) : field.type === "number" ? (
                              <input
                                id={inputId}
                                type="number"
                                class="haltd-cfg-input mono"
                                value={val}
                                onInput={(e) =>
                                  setFieldVal(p.id, field.key, (e.target as HTMLInputElement).value)
                                }
                              />
                            ) : (
                              <input
                                id={inputId}
                                type="text"
                                class="haltd-cfg-input mono"
                                value={val}
                                onInput={(e) =>
                                  setFieldVal(p.id, field.key, (e.target as HTMLInputElement).value)
                                }
                              />
                            )}
                          </label>
                        );
                      })}
                    </div>
                  ) : null}
                </div>

                {canToggle ? (
                  <div class="haltd-plugin-actions">
                    {isRunning && schema.length > 0 ? (
                      <button
                        type="button"
                        class="mini-btn"
                        onClick={() => {
                          void enablePlugin(p)
                            .then(async () => {
                              setStatusLine("");
                              await onChanged();
                              await fetchList();
                            })
                            .catch((err) =>
                              setStatusLine(err instanceof Error ? err.message : String(err)),
                            );
                        }}
                      >
                        {t("plugins.apply")}
                      </button>
                    ) : null}
                    <button
                      type="button"
                      class="mini-btn"
                      onClick={() => {
                        void (
                          isRunning ? client.call("plugin.disable", { id: p.id }) : enablePlugin(p)
                        )
                          .then(async () => {
                            setStatusLine("");
                            await onChanged();
                            await fetchList();
                          })
                          .catch((err) =>
                            setStatusLine(err instanceof Error ? err.message : String(err)),
                          );
                      }}
                    >
                      {isRunning ? t("plugins.disable") : t("plugins.enable")}
                    </button>
                  </div>
                ) : null}
              </div>
            );
          })
        )}
      </div>

      {statusLine ? <div class="haltd-plugins-msg">{statusLine}</div> : null}
    </>
  );
}

/** Open the interactive Plugins Manager modal (discover dirs, config, trust, enable/disable). */
export function openPluginsManagerModal(
  client: Client,
  workspace: string | null,
  onChanged: () => Promise<void>,
): void {
  const dialog = document.createElement("dialog");
  dialog.className = "haltd-plugins-dialog";
  const close = () => dialog.close();
  dialog.onclose = () => {
    render(null, dialog);
    dialog.remove();
  };
  document.body.append(dialog);
  render(
    <PluginsManagerView
      client={client}
      workspace={workspace}
      onChanged={onChanged}
      onClose={close}
    />,
    dialog,
  );
  dialog.showModal();
}
