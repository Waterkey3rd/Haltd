/**
 * Declarative Mode/Source, Workspace More Menu, Target Events Popovers, and Help Modal.
 */

import { getLocale, t } from "../../i18n";
import { KitIcon } from "../../kit/ui";
import type { ThemePreference } from "../../theme";
import { surfaceToPath, type WorkbenchSurface } from "../../workbench/surface";
import { eventKindInfo } from "../cursors";
import { KEYBOARD_HELP, MOUSE_HELP, type ShortcutHelpItem } from "../keymap";
import { isPresetDirty } from "../presets";
import type { TimelineStore } from "../store";
import { buildRateOptions, formatRateHz } from "../toolbar";
import { AnchoredPopover, CLOSE_ICON_PATH, ModalBackdrop } from "./AnchoredPopover";
import { ExportPopover, PresetPopover } from "./PresetsExportPopovers";

const NOTABLE_EVENT_KINDS = new Set([1, 3, 4, 6, 7]);

function ModePopover({ store }: { store: TimelineStore }) {
  const { state } = store;
  const runs = store.runs.value;
  const rateReply = store.rateReply.value;
  const isReplay = Boolean(state.offlineView);
  const rateOptions = buildRateOptions(rateReply.maxHz, rateReply.rateHz);

  return (
    <AnchoredPopover
      id="mode-popover"
      className="chrome-popover mode-popover"
      anchorId="mode-pill-btn"
      title={t("tl.modePill.heading")}
      onClose={() => store.closePopovers()}
    >
      <div class="popover-body chrome-popover-body">
        <div class="menu-section">
          <label class="menu-field">
            <span class="menu-field-label">{t("tl.source.label")}</span>
            <select
              id="recording-source"
              value={state.offlineView?.dir ?? "live"}
              onChange={(e) => {
                store.closePopovers();
                void store.recordingUi.openRecordingSource(
                  (e.target as HTMLSelectElement).value || "live",
                );
              }}
            >
              <optgroup label={t("tl.source.groupLive")}>
                <option value="live">{t("tl.source.live")}</option>
              </optgroup>
              {runs.length > 0 && (
                <optgroup label={t("tl.source.groupPlayback")}>
                  {runs.map((run) => {
                    const date = run.modifiedUnixMs
                      ? new Date(run.modifiedUnixMs).toLocaleString()
                      : "";
                    return (
                      <option key={run.dir} value={run.dir} title={run.dir}>
                        {`${date} · ${run.runId.slice(-8)}`}
                      </option>
                    );
                  })}
                </optgroup>
              )}
            </select>
          </label>
        </div>

        {!isReplay ? (
          <div id="mode-live-controls" class="menu-section">
            <div class="menu-section-title">{t("tl.modePill.targetHeading")}</div>
            <div class="menu-row-inline">
              <fieldset
                class="btn-cluster"
                aria-label="Target MCU control"
                style={{ border: 0, margin: 0, padding: 0 }}
              >
                <button
                  type="button"
                  id="target-go"
                  class="icon-btn"
                  title={t("tl.go.title")}
                  onClick={() => void store.sendTargetControl("go")}
                >
                  <svg class="icon" viewBox="0 0 16 16" fill="currentColor" aria-hidden="true">
                    <path d="M4.5 3.2 12.5 8l-8 4.8V3.2Z" />
                  </svg>
                </button>
                <button
                  type="button"
                  id="target-halt"
                  class="icon-btn"
                  title={t("tl.halt.title")}
                  onClick={() => void store.sendTargetControl("halt")}
                >
                  <KitIcon path="M5.5 3.5v9M10.5 3.5v9" size={14} class="icon" strokeWidth={1.6} />
                </button>
                <button
                  type="button"
                  id="target-reset"
                  class="icon-btn"
                  title={t("tl.reset.title")}
                  onClick={() => void store.sendTargetControl("reset")}
                >
                  <KitIcon
                    path="M13 8a5 5 0 1 1-1.35-3.4M13.2 2.6v2.9h-2.9"
                    size={14}
                    class="icon"
                  />
                </button>
              </fieldset>
              <label
                class="menu-inline-select"
                title={t("tl.sample.titleMax", { max: formatRateHz(rateReply.maxHz) })}
              >
                <span class="control-label">{t("tl.sample.label")}</span>
                <select
                  id="rate"
                  class={rateReply.rateHz === 0 ? "off" : undefined}
                  value={String(rateReply.rateHz)}
                  onChange={(e) =>
                    void store.setSampleRate(Number((e.target as HTMLSelectElement).value))
                  }
                >
                  {rateOptions.map((o) => (
                    <option key={o.value} value={String(o.value)}>
                      {o.label}
                    </option>
                  ))}
                </select>
              </label>
            </div>
          </div>
        ) : (
          <div id="mode-replay-actions" class="menu-section">
            <div class="menu-row-inline">
              <button
                type="button"
                id="mode-replay-analyze"
                class="btn-primary"
                onClick={() => {
                  store.closePopovers();
                  store.recordingUi.openAnalysis(state.offlineView?.dir);
                }}
              >
                {t("tl.preview.analysis")}
              </button>
              <button
                type="button"
                id="mode-replay-back"
                onClick={() => {
                  store.closePopovers();
                  void store.recordingUi.openRecordingSource("live");
                }}
              >
                {t("tl.rec.backToLive")}
              </button>
            </div>
          </div>
        )}
      </div>
    </AnchoredPopover>
  );
}

function MorePopover({ store }: { store: TimelineStore }) {
  const { state } = store;
  const activeSurface = store.activeSurface.value;
  const dirty = isPresetDirty(state, store.rateReply.value.rateHz);
  const groups = [...new Set(state.series.map((s) => s.group).filter(Boolean) as string[])];
  const morePluginActions = store.registry.getToolbarActions("more");

  return (
    <AnchoredPopover
      id="more-popover"
      className="chrome-popover more-popover"
      anchorId="more-menu-btn"
      alignRight
      title={t("tl.more.heading")}
      onClose={() => store.closePopovers()}
    >
      <div class="popover-body chrome-popover-body">
        <div class="menu-section more-nav-fallback">
          <div class="menu-section-title">{t("tl.more.views")}</div>
          <nav class="menu-btn-grid" aria-label="Haltd views overflow">
            {(
              [
                ["timeline", "nav.timeline"],
                ["console", "nav.rtt"],
                ["watch", "nav.watch"],
                ["info", "nav.info"],
              ] as const satisfies ReadonlyArray<[WorkbenchSurface, Parameters<typeof t>[0]]>
            ).map(([surf, key]) => (
              <a
                key={surf}
                class={`menu-link-btn${activeSurface === surf ? " is-active" : ""}`}
                href={surfaceToPath(surf)}
                onClick={(e) => {
                  e.preventDefault();
                  store.selectSurface(surf);
                }}
              >
                {t(key)}
              </a>
            ))}
          </nav>
        </div>

        <div class="menu-section">
          <div class="menu-section-title">{t("tl.more.addOpts")}</div>
          <div class="menu-row-inline">
            <select
              id="mode"
              title={t("tl.mode.title")}
              value={store.addMode.value}
              onChange={(e) => {
                store.addMode.value = (e.target as HTMLSelectElement).value;
              }}
            >
              <option value="auto">{t("tl.mode.auto")}</option>
              <option value="hss">{t("tl.mode.hss")}</option>
              <option value="poll">{t("tl.mode.poll")}</option>
              <option value="rtt">{t("tl.mode.rtt")}</option>
            </select>
            <input
              id="group"
              list="group-suggestions"
              placeholder={t("tl.group.placeholder")}
              title={t("tl.group.title")}
              autocomplete="off"
              spellcheck={false}
              value={store.addGroup.value}
              onInput={(e) => {
                store.addGroup.value = (e.target as HTMLInputElement).value;
              }}
            />
            <datalist id="group-suggestions">
              {groups.map((g) => (
                <option key={g} value={g} />
              ))}
            </datalist>
          </div>
        </div>

        <div class="menu-section">
          <div class="menu-section-title">{t("tl.more.display")}</div>
          <div class="menu-btn-grid">
            <button
              type="button"
              id="layout-mode"
              aria-pressed={state.splitLanes}
              title={t("tl.layout.title")}
              onClick={() => store.toggleSplitLanes()}
            >
              {t(state.splitLanes ? "tl.layout.split" : "tl.layout.grouped")}
            </button>
            <button
              type="button"
              id="toggle-band"
              aria-pressed={state.showBands}
              title={t("tl.bands.title")}
              onClick={() => store.toggleShowBands()}
            >
              {t("tl.bands.label")}
            </button>
            <button
              type="button"
              id="preset-btn"
              title={
                state.activePresetName
                  ? t("tl.presets.btnTitleActive", {
                      name: state.activePresetName,
                      dirty: dirty ? t("tl.presets.dirtySuffix") : "",
                    })
                  : t("tl.presets.title")
              }
              onClick={() => store.openPopover("presets")}
            >
              <span id="preset-label">{state.activePresetName ?? t("tl.presets.label")}</span>
              {dirty && <span id="preset-dirty" class="dirty-dot" title={t("tl.presets.dirty")} />}
            </button>
            <button
              type="button"
              id="preset-save"
              title={t("tl.presets.saveTitle")}
              onClick={() => {
                if (state.activePresetName) {
                  void store.presetController.savePresetAs(
                    state.activePresetName,
                    state.activePresetName,
                  );
                } else {
                  store.openPopover("presets", { focusSave: true });
                }
              }}
            >
              {t("tl.presets.saveBtn")}
            </button>
          </div>
        </div>

        <div class="menu-section">
          <div class="menu-section-title">{t("tl.more.analysisTools")}</div>
          <div class="menu-btn-grid">
            <button
              type="button"
              id="preview-analysis"
              onClick={() => {
                store.closePopovers();
                store.recordingUi.openAnalysis();
              }}
            >
              {t("tl.preview.analysis")}
            </button>
            <button
              type="button"
              id="preview-bundle"
              onClick={() => {
                store.closePopovers();
                store.recordingUi.openBundle();
              }}
            >
              {t("tl.preview.bundle")}
            </button>
            <button
              type="button"
              id="preview-tools"
              onClick={() => {
                store.closePopovers();
                store.recordingUi.openTools();
              }}
            >
              {t("tl.preview.tools")}
            </button>
            <button
              type="button"
              id="timeline-plugins-btn"
              title={t("tl.plugins.title")}
              onClick={() => store.openPluginsModal()}
            >
              {t("tl.plugins.label")}
            </button>
            <button
              type="button"
              id="export"
              title={t("tl.export.title")}
              onClick={() => store.openPopover("export")}
            >
              {t("tl.export.label")}
            </button>
            <button
              type="button"
              id="snapshot"
              title={t("tl.snapshot.title")}
              onClick={() => {
                store.closePopovers();
                store.exportPng();
              }}
            >
              {t("tl.snapshot.label")}
            </button>
            {morePluginActions.map((act) => (
              <button
                key={act.id}
                type="button"
                aria-pressed={act.active?.()}
                title={act.tooltip?.()}
                onClick={() => {
                  store.closePopovers();
                  void act.run();
                }}
              >
                {act.label()}
              </button>
            ))}
          </div>
        </div>

        <div class="menu-section">
          <div class="menu-section-title">{t("tl.more.prefs")}</div>
          <div class="menu-row-inline">
            <select
              id="theme-select"
              aria-label="Theme"
              title={t("theme.title")}
              value={store.themeManager.getPreference()}
              onChange={(e) =>
                store.setThemePreference((e.target as HTMLSelectElement).value as ThemePreference)
              }
            >
              <option value="auto">{t("theme.auto")}</option>
              <option value="dark">{t("theme.dark")}</option>
              <option value="light">{t("theme.light")}</option>
              <option value="hc-dark">{t("theme.hcDark")}</option>
              <option value="hc-light">{t("theme.hcLight")}</option>
            </select>
            <button
              type="button"
              class="mini-btn"
              title={t("nav.langToggle")}
              onClick={() => store.toggleLanguage()}
            >
              {getLocale() === "zh-CN" ? "EN" : "中文"}
            </button>
            <button
              type="button"
              id="help-btn"
              class="mini-btn"
              title={t("tl.help.title")}
              onClick={() => {
                store.closePopovers();
                store.helpOpen.value = true;
              }}
            >
              ?
            </button>
          </div>
        </div>
      </div>
    </AnchoredPopover>
  );
}

function EventsPopover({ store }: { store: TimelineStore }) {
  const notable = store.state.allEvents.filter((e) => NOTABLE_EVENT_KINDS.has(e.kind));
  return (
    <AnchoredPopover
      id="events-popover"
      className="events-popover"
      anchorId="events-btn"
      alignRight
      bottomAnchor
      title={t("tl.events.heading")}
      onClose={() => store.closePopovers()}
    >
      <div id="events-list" class="popover-body">
        {notable.length === 0 ? (
          <div class="drawer-empty">{t("tl.events.empty")}</div>
        ) : (
          notable
            .slice(-60)
            .reverse()
            .map((ev, i) => {
              const info = eventKindInfo(store.state, ev.kind);
              return (
                <button
                  key={`${ev.t}-${ev.kind}-${i}`}
                  type="button"
                  class="event-row"
                  title={t("tl.events.jumpTitle")}
                  onClick={() => store.jumpToEvent(ev)}
                >
                  <span class={`event-tag ${info.cls}`}>{info.label}</span>
                  <span>t = {ev.t.toFixed(4)} s</span>
                </button>
              );
            })
        )}
      </div>
    </AnchoredPopover>
  );
}

function HelpGrid({ items }: { items: readonly ShortcutHelpItem[] }) {
  return (
    <div class="help-grid">
      {items.map((item) => (
        <>
          <div key={`k-${item.descriptionKey}`}>
            <kbd>{item.keysKey ? t(item.keysKey) : item.keys}</kbd>
          </div>
          <div key={`d-${item.descriptionKey}`}>{t(item.descriptionKey)}</div>
        </>
      ))}
    </div>
  );
}

export function TopPopovers({ store }: { store: TimelineStore }) {
  void store.uiRev.value;
  void store.localeTick.value;
  void store.registry.version.value;
  const open = store.activePopover.value;

  return (
    <>
      {open === "mode" && <ModePopover store={store} />}
      {open === "more" && <MorePopover store={store} />}
      {open === "presets" && <PresetPopover store={store} />}
      {open === "export" && <ExportPopover store={store} />}
      {open === "events" && <EventsPopover store={store} />}
      {store.helpOpen.value && (
        <ModalBackdrop
          id="help-modal"
          onClose={() => {
            store.helpOpen.value = false;
          }}
        >
          <div class="modal-card modal-wide" role="dialog" aria-labelledby="help-title">
            <div class="modal-header">
              <h3 id="help-title">{t("tl.help.heading")}</h3>
              <button
                type="button"
                id="help-close"
                class="mini-btn icon-only-mini"
                title={t("common.close")}
                onClick={() => {
                  store.helpOpen.value = false;
                }}
              >
                <KitIcon path={CLOSE_ICON_PATH} size={13} class="icon" strokeWidth={1.5} />
              </button>
            </div>
            <div class="modal-body help-columns">
              <div>
                <h4 class="help-subtitle">{t("tl.help.mouse")}</h4>
                <HelpGrid items={MOUSE_HELP} />
              </div>
              <div>
                <h4 class="help-subtitle">{t("tl.help.keyboard")}</h4>
                <HelpGrid items={KEYBOARD_HELP} />
              </div>
            </div>
          </div>
        </ModalBackdrop>
      )}
    </>
  );
}
