/**
 * Declarative 38px single-row Workbench Top Bar (`#toolbar`).
 * Renders Mode Pill, Capture controls, Omnibox, Timebase, Surface Navigation
 * (including plugin `slot: "panel"` surfaces), plugin primary toolbar actions,
 * Split toggle, and Overflow menu trigger.
 */

import { useEffect, useRef, useState } from "preact/hooks";
import { t } from "../../i18n";
import { KitIcon } from "../../kit/ui";
import { surfaceToPath, type WorkbenchSurface } from "../../workbench/surface";
import { formatSeconds, spanSeconds } from "../math";
import { isExternalOrLiveDerived } from "../seriesSource";
import { nowSeconds } from "../state";
import type { TimelineStore } from "../store";
import { formatRateHz, formatRecordLabel } from "../toolbar";

const DIVISION_OPTIONS: ReadonlyArray<[string, string]> = [
  ["0.0001", "100 µs/div"],
  ["0.0002", "200 µs/div"],
  ["0.0005", "500 µs/div"],
  ["0.001", "1 ms/div"],
  ["0.002", "2 ms/div"],
  ["0.005", "5 ms/div"],
  ["0.01", "10 ms/div"],
  ["0.02", "20 ms/div"],
  ["0.05", "50 ms/div"],
  ["0.1", "100 ms/div"],
  ["0.2", "200 ms/div"],
  ["0.5", "500 ms/div"],
  ["1", "1 s/div"],
  ["2", "2 s/div"],
  ["5", "5 s/div"],
  ["10", "10 s/div"],
  ["30", "30 s/div"],
];

const NAV_ITEMS: ReadonlyArray<{ surface: WorkbenchSurface; labelKey: Parameters<typeof t>[0] }> = [
  { surface: "timeline", labelKey: "nav.timeline" },
  { surface: "console", labelKey: "nav.rtt" },
  { surface: "watch", labelKey: "nav.watch" },
  { surface: "info", labelKey: "nav.info" },
];

export function TopBar({ store }: { store: TimelineStore }) {
  void store.uiRev.value;
  void store.localeTick.value;
  void store.recordTick.value;
  void store.registry.version.value;

  const { state } = store;
  const activeSurface = store.activeSurface.value;
  const activePluginSurface = store.activePluginSurface.value;
  const split = store.splitSurface.value;
  const openPopover = store.activePopover.value;
  const deviceLabel = store.deviceLabel.value;
  const addMode = store.addMode.value;

  const [expr, setExpr] = useState("");
  const [remoteOpts, setRemoteOpts] = useState<Array<{ label: string; value: string }>>([]);
  const exprRef = useRef<HTMLInputElement>(null);

  useEffect(() => {
    store.bindExprInput(exprRef.current);
    return () => store.bindExprInput(null);
  }, [store]);

  useEffect(() => {
    const query = expr.trim();
    if (addMode === "rtt" || query.length < 2) {
      setRemoteOpts([]);
      return;
    }
    let cancelled = false;
    const timer = window.setTimeout(() => {
      void store.client
        .call<{ items: Array<{ name: string; type: string }> }>("symbols.complete", {
          query,
          limit: 40,
        })
        .then((reply) => {
          if (cancelled) return;
          const seen = new Set<string>();
          const next: Array<{ label: string; value: string }> = [];
          for (const item of reply.items ?? []) {
            if (!seen.has(item.name)) {
              seen.add(item.name);
              next.push({ label: `${item.name} — ${item.type}`, value: item.name });
            }
          }
          const q = query.toLowerCase();
          for (const hist of state.exprHistory) {
            if (!seen.has(hist) && hist.toLowerCase().includes(q)) {
              seen.add(hist);
              next.push({ label: hist, value: hist });
            }
          }
          setRemoteOpts(next);
        })
        .catch(() => !cancelled && setRemoteOpts([]));
    }, 120);
    return () => {
      cancelled = true;
      window.clearTimeout(timer);
    };
  }, [expr, addMode, store.client, state.exprHistory]);

  const offline = state.offlineView;
  const isReplay = Boolean(offline);
  const extCount = state.series.filter(isExternalOrLiveDerived).length;

  let pillCls = "is-disconnected";
  let dotCls = "disconnected";
  let pillText = t("tl.modePill.liveDisconnected");
  if (offline) {
    pillCls = "is-replay";
    dotCls = "replay";
    pillText = t("tl.modePill.replay", { label: offline.runId.slice(-8) });
  } else if (state.lastConnectedTarget) {
    pillCls = "is-live";
    dotCls = "connected";
    const ratePart = state.sampleRateHz > 0 ? ` · ${formatRateHz(state.sampleRateHz)}` : "";
    pillText = `${deviceLabel || "Target"}${ratePart}`;
  } else if (extCount > 0) {
    pillCls = "is-external";
    dotCls = "connected";
    pillText = t("tl.modePill.liveExternal", { count: extCount });
  }

  const followLag = !state.followLive ? Math.max(0, nowSeconds(state) - state.viewEnd) : 0;
  const followTitle =
    !state.followLive && followLag > 0.05
      ? `${t("tl.follow.title")} (${t("tl.follow.paused")} -${formatSeconds(followLag)})`
      : t("tl.follow.title");

  const recElapsed =
    state.recording && state.recordingStartedAt !== null
      ? Math.max(0, nowSeconds(state) - state.recordingStartedAt)
      : 0;
  const recTime = formatRecordLabel(recElapsed);
  const recPts =
    state.recordingSamples >= 1000
      ? `${(state.recordingSamples / 1000).toFixed(1)}k`
      : String(Math.max(0, state.recordingSamples));

  const suggestions =
    remoteOpts.length > 0
      ? remoteOpts
      : (addMode === "rtt" ? state.rttSignals.map((s) => s.name) : state.exprHistory).map((v) => ({
          label: v,
          value: v,
        }));

  const primaryPluginActions = store.registry.getToolbarActions("primary");
  const extraSurfaces = store.registry.getSurfaces();
  const splitTitle =
    split === "console"
      ? t("wb.split.console")
      : split === "watch"
        ? t("wb.split.watch")
        : t("wb.split.title");

  return (
    <header id="toolbar">
      <div class="toolbar-row toolbar-row-single">
        <button
          type="button"
          id="mode-pill-btn"
          class={`mode-pill ${pillCls}`}
          aria-expanded={openPopover === "mode"}
          aria-haspopup="true"
          title={t("tl.modePill.title")}
          onClick={(e) => {
            e.stopPropagation();
            store.togglePopover("mode");
          }}
        >
          <span id="mode-pill-dot" class={`status-dot ${dotCls}`} />
          <span id="mode-pill-text" class="mode-pill-text mono">
            {pillText}
          </span>
          <svg class="icon icon-caret" viewBox="0 0 16 16" aria-hidden="true">
            <path
              fill="currentColor"
              d="M4.2 6.2a.6.6 0 0 1 .85 0L8 9.15l2.95-2.95a.6.6 0 1 1 .85.85l-3.38 3.38a.6.6 0 0 1-.85 0L4.2 7.05a.6.6 0 0 1 0-.85z"
            />
          </svg>
        </button>

        <div class="toolbar-group toolbar-capture">
          <button
            type="button"
            id="follow"
            hidden={isReplay}
            aria-pressed={state.followLive}
            title={followTitle}
            onClick={() => store.toggleFollow()}
          >
            {t(state.followLive ? "tl.follow.following" : "tl.follow.paused")}
          </button>
          <button
            type="button"
            id="record"
            hidden={isReplay}
            class={state.recording ? "active" : undefined}
            title={
              state.recording
                ? t("tl.record.activeTitle", { time: recTime, pts: recPts })
                : t("tl.record.title")
            }
            onClick={() => void store.toggleRecording()}
          >
            {state.recording ? (
              <>
                <span class="rec-dot-pulse" />
                <span class="rec-btn-text">{recTime}</span>
              </>
            ) : (
              t("tl.record.label")
            )}
          </button>
        </div>

        <form
          id="add"
          class="toolbar-group add-form omnibox-form"
          title={t("tl.addForm.title")}
          onSubmit={(e) => {
            e.preventDefault();
            if (!expr.trim()) return;
            void store.addExpression(expr).then(() => setExpr(""));
          }}
        >
          <div class="input-with-icon omnibox-input-wrap">
            <KitIcon path="M8 3.5v9M3.5 8h9" size={14} class="icon" strokeWidth={1.5} />
            <input
              ref={exprRef}
              id="expr"
              list="expr-suggestions"
              placeholder={t("tl.omnibox.placeholder")}
              autocomplete="off"
              spellcheck={false}
              value={expr}
              onInput={(e) => setExpr((e.target as HTMLInputElement).value)}
            />
            <datalist id="expr-suggestions">
              {suggestions.map((opt) => (
                <option key={opt.value} value={opt.value}>
                  {opt.label}
                </option>
              ))}
            </datalist>
            <button
              type="button"
              id="cmd-palette-btn"
              class="omnibox-kbd-btn"
              title={t("tl.cmd.title")}
              onClick={() => store.openCommandPalette()}
            >
              <kbd>⌘K</kbd>
            </button>
          </div>
          <button type="submit" class="btn-primary omnibox-add-btn" title={t("tl.add.title")}>
            <span>{t("tl.add.label")}</span>
          </button>
        </form>

        <span class="spacer" />

        {primaryPluginActions.length > 0 && (
          <div class="toolbar-group toolbar-plugin-actions">
            {primaryPluginActions.map((act) => (
              <button
                key={act.id}
                type="button"
                class="mini-btn plugin-toolbar-btn"
                aria-pressed={act.active?.()}
                title={act.tooltip?.()}
                onClick={() => void act.run()}
              >
                {act.label()}
              </button>
            ))}
          </div>
        )}

        <div class="toolbar-group toolbar-timebase">
          <select
            id="division"
            class="compact-select mono"
            title={t("tl.timeDiv.title")}
            value={String(state.division)}
            onChange={(e) => store.setDivision(Number((e.target as HTMLSelectElement).value))}
          >
            {DIVISION_OPTIONS.map(([val, label]) => (
              <option key={val} value={val}>
                {label}
              </option>
            ))}
          </select>
          <span id="span-label" class="span-badge mono" title={t("tl.span.title")}>
            {formatSeconds(spanSeconds(state.division))}
          </span>
          <button
            type="button"
            id="fit-btn"
            title={t("tl.fit.title")}
            onClick={() => store.seriesActions.fitAllHistory()}
          >
            {t("tl.fit.label")}
          </button>
        </div>

        <nav class="page-nav toolbar-nav" aria-label="Haltd views">
          {NAV_ITEMS.map(({ surface, labelKey }) => {
            const active = activePluginSurface === null && activeSurface === surface;
            return (
              <a
                key={surface}
                class={`page-nav-tab${active ? " is-active" : ""}`}
                href={surfaceToPath(surface)}
                data-surface-link={surface}
                aria-current={active ? "page" : undefined}
                onClick={(e) => {
                  if (e.metaKey || e.ctrlKey || e.shiftKey || e.altKey || e.button !== 0) return;
                  e.preventDefault();
                  store.selectSurface(surface);
                }}
              >
                {t(labelKey)}
              </a>
            );
          })}
          {extraSurfaces.map((surf) => {
            const active = activePluginSurface === surf.id;
            return (
              <button
                key={surf.id}
                type="button"
                class={`page-nav-tab page-nav-plugin-tab${active ? " is-active" : ""}`}
                aria-current={active ? "page" : undefined}
                onClick={() => store.selectPluginSurface(surf.id)}
              >
                {surf.title()}
              </button>
            );
          })}
        </nav>

        <button
          type="button"
          id="split-toggle-btn"
          class="icon-btn split-toggle-btn"
          aria-pressed={
            activePluginSurface === null && activeSurface === "timeline" && split !== null
          }
          title={splitTitle}
          onClick={() => store.cycleSplit()}
        >
          <svg
            class="icon"
            viewBox="0 0 16 16"
            fill="none"
            stroke="currentColor"
            stroke-width="1.35"
            stroke-linejoin="round"
            aria-hidden="true"
          >
            <rect x="2" y="2.5" width="12" height="11" rx="1.2" />
            <path d="M2 9.5h12" />
          </svg>
        </button>

        <button
          type="button"
          id="alt-cmd-btn"
          class="omnibox-kbd-btn alt-cmd-btn"
          title={t("tl.cmd.title")}
          onClick={() => store.openCommandPalette()}
        >
          <kbd>⌘K</kbd>
        </button>

        <button
          type="button"
          id="more-menu-btn"
          class="icon-btn more-menu-btn"
          aria-expanded={openPopover === "more"}
          aria-haspopup="true"
          title={t("tl.more.title")}
          onClick={(e) => {
            e.stopPropagation();
            store.togglePopover("more");
          }}
        >
          <svg class="icon" viewBox="0 0 16 16" fill="currentColor" aria-hidden="true">
            <circle cx="3.2" cy="8" r="1.35" />
            <circle cx="8" cy="8" r="1.35" />
            <circle cx="12.8" cy="8" r="1.35" />
          </svg>
        </button>
      </div>
    </header>
  );
}
