/**
 * Declarative Preact Plugins & Sources Manager modal shared across the SPA Workbench.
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

const FIELD_KEYS: Record<string, Parameters<typeof t>[0]> = {
  port: "plugins.field.port",
  baud: "plugins.field.baud",
  name: "plugins.field.name",
};
const localizedFieldLabel = (f: PluginConfigFieldInfo) =>
  FIELD_KEYS[f.key.toLowerCase()] ? t(FIELD_KEYS[f.key.toLowerCase()]) : f.label || f.key;

const pluginRoleHint = (p: PluginSummaryInfo) =>
  t(
    p.id === "haltd.builtin.fft"
      ? "plugins.hint.fft"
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
  const [draftConfigs, setDraftConfigs] = useState<Record<string, Record<string, string>>>({});
  const [statusLine, setStatusLine] = useState("");

  const fetchList = useCallback(
    async (extraDir?: string) => {
      try {
        const reply = await client.call<{
          plugins: PluginSummaryInfo[];
          liveOperators: LiveOperatorSummary[];
          searchDirs?: string[];
        }>("plugin.list", {
          ...(workspace ? { workspace } : {}),
          ...(extraDir ? { dir: extraDir } : {}),
        });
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

  const setFieldVal = (pluginId: string, key: string, val: string) =>
    setDraftConfigs((prev) => ({ ...prev, [pluginId]: { ...(prev[pluginId] ?? {}), [key]: val } }));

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
      const val = (
        draftConfigs[p.id]?.[f.key] ??
        p.activeConfig?.[f.key] ??
        f.default ??
        ""
      ).trim();
      if (val) config[f.key] = val;
    }
    await client.call("plugin.enable", {
      id: p.id,
      trust,
      ...(trust ? { trustDigest: p.trustDigest } : {}),
      ...(Object.keys(config).length > 0 ? { config } : {}),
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
      .catch((err) => setStatusLine(err instanceof Error ? err.message : String(err)));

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
        <div class="haltd-plugins-dirs mono">
          {t("plugins.searchPaths")}: {searchDirs.join(" · ")}
        </div>
      )}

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
                    {p.description && ` — ${p.description}`}
                  </div>
                  <div class="haltd-plugin-hint">{pluginRoleHint(p)}</div>
                  {p.runState?.state === "crashed" ? (
                    <div class="haltd-plugin-err mono">
                      {t("plugins.crashed")}: {p.runState.lastError || t("plugins.processExited")}
                    </div>
                  ) : p.runState?.state === "running" ? (
                    <div class="haltd-plugin-ok">{t("plugins.running")}</div>
                  ) : null}

                  {schema.length > 0 && (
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
                  )}
                </div>

                {canToggle && (
                  <div class="haltd-plugin-actions">
                    {isRunning && schema.length > 0 && (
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
                      onClick={() =>
                        runToggle(
                          isRunning ? client.call("plugin.disable", { id: p.id }) : enablePlugin(p),
                        )
                      }
                    >
                      {t(isRunning ? "plugins.disable" : "plugins.enable")}
                    </button>
                  </div>
                )}
              </div>
            );
          })
        )}
      </div>

      {statusLine && <div class="haltd-plugins-msg">{statusLine}</div>}
    </>
  );
}

export function openPluginsManagerModal(
  client: Client,
  workspace: string | null,
  onChanged: () => Promise<void>,
): void {
  const dialog = Object.assign(document.createElement("dialog"), {
    className: "haltd-plugins-dialog",
  });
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
      onClose={() => dialog.close()}
    />,
    dialog,
  );
  dialog.showModal();
}
