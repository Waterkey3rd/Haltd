/**
 * AnchoredPopover, ModalBackdrop, Mode/Source, More menu, Events, and Help modal.
 */

import type { ComponentChildren } from "preact";
import { useEffect, useRef } from "preact/hooks";
import { getLocale, t } from "../../i18n";
import { KIT_ICONS, KitIcon } from "../../kit/ui";
import type { ThemePreference } from "../../theme";
import { surfaceToPath, type WorkbenchSurface } from "../../workbench/surface";
import { eventKindInfo } from "../cursors";
import { KEYBOARD_HELP, MOUSE_HELP, type ShortcutHelpItem } from "../keymap";
import { isPresetDirty } from "../presets";
import type { TimelineStore } from "../store";
import { buildRateOptions, formatRateHz } from "../toolbar";
import { ExportPopover, PresetPopover } from "./PresetExportPopovers";

const NOTABLE_EVENT_KINDS = new Set([1, 3, 4, 6, 7]);
type TKey = Parameters<typeof t>[0];

export function AnchoredPopover(props: {
  id: string;
  className: string;
  anchorId: string;
  alignRight?: boolean;
  bottomAnchor?: boolean;
  title: string;
  onClose: () => void;
  children: ComponentChildren;
}) {
  const ref = useRef<HTMLDivElement>(null);
  useEffect(() => {
    const pos = () => {
      const pop = ref.current;
      const anchor = document.getElementById(props.anchorId);
      if (!pop || !anchor) return;
      const r = anchor.getBoundingClientRect();
      const rightPx = `${Math.max(8, Math.round(window.innerWidth - r.right))}px`;
      Object.assign(
        pop.style,
        props.bottomAnchor
          ? {
              top: "auto",
              bottom: `${Math.max(32, window.innerHeight - r.top + 6)}px`,
              left: "auto",
              right: rightPx,
            }
          : {
              bottom: "auto",
              top: `${Math.round(r.bottom + 6)}px`,
              left: props.alignRight
                ? "auto"
                : `${Math.max(8, Math.min(r.left, window.innerWidth - 348))}px`,
              right: props.alignRight ? rightPx : "auto",
            },
      );
    };
    pos();
    const onDown = (e: MouseEvent) => {
      const target = e.target as Node | null;
      if (
        !target ||
        ref.current?.contains(target) ||
        document.getElementById(props.anchorId)?.contains(target)
      )
        return;
      props.onClose();
    };
    window.addEventListener("resize", pos);
    document.addEventListener("mousedown", onDown);
    return () => {
      window.removeEventListener("resize", pos);
      document.removeEventListener("mousedown", onDown);
    };
  }, [props.anchorId, props.alignRight, props.bottomAnchor, props.onClose]);

  return (
    <div ref={ref} id={props.id} class={`ui-pop ui-col popover ${props.className}`}>
      <div class="ui-row popover-header">
        <span>{props.title}</span>
        <button
          type="button"
          class="mini-btn icon-only-mini"
          title={t("common.close")}
          aria-label={t("common.close")}
          onClick={props.onClose}
        >
          <KitIcon path={KIT_ICONS.close} size={13} class="icon" strokeWidth={1.5} />
        </button>
      </div>
      {props.children}
    </div>
  );
}

export function ModalBackdrop(props: {
  id?: string;
  onClose: () => void;
  children: ComponentChildren;
}) {
  const ref = useRef<HTMLDivElement>(null);
  useEffect(() => {
    const onDown = (e: MouseEvent) => {
      if (e.target === ref.current) props.onClose();
    };
    window.addEventListener("mousedown", onDown);
    return () => window.removeEventListener("mousedown", onDown);
  }, [props.onClose]);
  return (
    <div ref={ref} id={props.id} class="modal-backdrop">
      {props.children}
    </div>
  );
}

function ModePopover({ store }: { store: TimelineStore }) {
  const { state } = store;
  const runs = store.runs.value;
  const rate = store.rateReply.value;
  const ctrlBtns: ReadonlyArray<["go" | "halt" | "reset", string, TKey, string]> = [
    ["go", "target-go", "tl.go.title", KIT_ICONS.play],
    ["halt", "target-halt", "tl.halt.title", KIT_ICONS.pause],
    ["reset", "target-reset", "tl.reset.title", KIT_ICONS.refresh],
  ];

  return (
    <AnchoredPopover
      id="mode-popover"
      className="chrome-popover"
      anchorId="mode-pill-btn"
      title={t("tl.modePill.heading")}
      onClose={store.closePopovers}
    >
      <div class="ui-col popover-body chrome-popover-body">
        <div class="ui-col menu-section">
          <label class="ui-col" style="gap:4px">
            <span class="muted" style="font-size:11px">
              {t("tl.source.label")}
            </span>
            <select
              id="recording-source"
              style="width:100%"
              value={state.offlineView?.dir ?? "live"}
              onChange={(e) => {
                store.closePopovers();
                void store.openRecordingSource((e.target as HTMLSelectElement).value || "live");
              }}
            >
              <optgroup label={t("tl.source.groupLive")}>
                <option value="live">{t("tl.source.live")}</option>
              </optgroup>
              {runs.length > 0 && (
                <optgroup label={t("tl.source.groupPlayback")}>
                  {runs.map((r) => (
                    <option key={r.dir} value={r.dir} title={r.dir}>
                      {`${r.modifiedUnixMs ? new Date(r.modifiedUnixMs).toLocaleString() : ""} · ${r.runId.slice(-8)}`}
                    </option>
                  ))}
                </optgroup>
              )}
            </select>
          </label>
        </div>

        {!state.offlineView ? (
          <div id="mode-live-controls" class="ui-col menu-section">
            <div class="menu-section-title">{t("tl.modePill.targetHeading")}</div>
            <div class="ui-row menu-row-inline">
              <fieldset class="ui-seg" aria-label="Target MCU control" style="margin:0;padding:0">
                {ctrlBtns.map(([intent, id, titleKey, icon]) => (
                  <button
                    key={id}
                    type="button"
                    id={id}
                    class="icon-btn"
                    title={t(titleKey)}
                    onClick={() => void store.sendTargetControl(intent)}
                  >
                    <KitIcon path={icon} size={14} class="icon" strokeWidth={1.5} />
                  </button>
                ))}
              </fieldset>
              <label
                class="ui-row muted"
                style="flex:1;font-size:11.5px"
                title={t("tl.sample.titleMax", { max: formatRateHz(rate.maxHz) })}
              >
                <span>{t("tl.sample.label")}</span>
                <select
                  id="rate"
                  style="flex:1;min-width:0"
                  class={rate.rateHz === 0 ? "off" : undefined}
                  value={String(rate.rateHz)}
                  onChange={(e) =>
                    void store.setSampleRate(Number((e.target as HTMLSelectElement).value))
                  }
                >
                  {buildRateOptions(rate.maxHz, rate.rateHz).map((o) => (
                    <option key={o.value} value={String(o.value)}>
                      {o.label}
                    </option>
                  ))}
                </select>
              </label>
            </div>
          </div>
        ) : (
          <div id="mode-replay-actions" class="ui-col menu-section">
            <div class="ui-row">
              <button
                type="button"
                id="mode-replay-analyze"
                class="btn-primary"
                onClick={() => {
                  store.closePopovers();
                  store.openAnalysis(state.offlineView?.dir);
                }}
              >
                {t("tl.preview.analysis")}
              </button>
              <button
                type="button"
                id="mode-replay-back"
                onClick={() => {
                  store.closePopovers();
                  void store.openRecordingSource("live");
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
  void store.registry.version.value;
  const activeSurface = store.activeSurface.value;
  const dirty = isPresetDirty(state, store.rateReply.value.rateHz);
  const groups = [...new Set(state.series.map((s) => s.group).filter(Boolean) as string[])];
  const closeAnd = (fn: () => void) => () => {
    store.closePopovers();
    fn();
  };
  const toolBtns: ReadonlyArray<[string, TKey, () => void, TKey?]> = [
    ["preview-analysis", "tl.preview.analysis", closeAnd(() => store.openAnalysis())],
    ["preview-bundle", "tl.preview.bundle", closeAnd(() => store.openBundle())],
    ["open-approvals-btn", "tl.approvals.label", closeAnd(() => store.openDrawer("approvals"))],
    ["timeline-plugins-btn", "tl.plugins.label", store.openPluginsModal, "tl.plugins.title"],
    ["export", "tl.export.label", () => store.openPopover("export"), "tl.export.title"],
    ["snapshot", "tl.snapshot.label", closeAnd(() => store.exportPng()), "tl.snapshot.title"],
  ];

  return (
    <AnchoredPopover
      id="more-popover"
      className="chrome-popover"
      anchorId="more-menu-btn"
      alignRight
      title={t("tl.more.heading")}
      onClose={store.closePopovers}
    >
      <div class="ui-col popover-body chrome-popover-body">
        <div class="ui-col menu-section more-nav-fallback">
          <div class="menu-section-title">{t("tl.more.views")}</div>
          <nav class="menu-btn-grid" aria-label="Haltd views overflow">
            {(
              [
                ["timeline", "nav.timeline"],
                ["console", "nav.rtt"],
                ["info", "nav.info"],
              ] as const satisfies ReadonlyArray<[WorkbenchSurface, TKey]>
            ).map(([surf, key]) => (
              <a
                key={surf}
                class={`trunc menu-link-btn${activeSurface === surf ? " is-active" : ""}`}
                href={surfaceToPath(surf)}
                onClick={(e) => {
                  e.preventDefault();
                  store.selectSurface(surf);
                }}
              >
                {t(key)}
              </a>
            ))}
            {store.registry.getSurfaces().map((surf) => (
              <a
                key={surf.id}
                class={`trunc menu-link-btn${activeSurface === surf.id ? " is-active" : ""}`}
                href={surf.path ?? "#"}
                onClick={(e) => {
                  e.preventDefault();
                  store.openAnySurface(surf.id);
                }}
              >
                {surf.title()}
              </a>
            ))}
          </nav>
        </div>

        <div class="ui-col menu-section">
          <div class="menu-section-title">{t("tl.more.addOpts")}</div>
          <div class="ui-row menu-row-inline">
            <select
              id="mode"
              title={t("tl.mode.title")}
              value={store.addMode.value}
              onChange={(e) => {
                store.addMode.value = (e.target as HTMLSelectElement).value;
              }}
            >
              {(["auto", "hss", "poll", "rtt"] as const).map((m) => (
                <option key={m} value={m}>
                  {t(`tl.mode.${m}`)}
                </option>
              ))}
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

        <div class="ui-col menu-section">
          <div class="menu-section-title">{t("tl.more.display")}</div>
          <div class="menu-btn-grid">
            <button
              type="button"
              id="layout-mode"
              aria-pressed={state.splitLanes}
              title={t("tl.layout.title")}
              onClick={store.toggleSplitLanes}
            >
              {t(state.splitLanes ? "tl.layout.split" : "tl.layout.grouped")}
            </button>
            <button
              type="button"
              id="toggle-band"
              aria-pressed={state.showBands}
              title={t("tl.bands.title")}
              onClick={store.toggleShowBands}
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
              onClick={() =>
                state.activePresetName
                  ? void store.presetController.savePresetAs(
                      state.activePresetName,
                      state.activePresetName,
                    )
                  : store.openPopover("presets", { focusSave: true })
              }
            >
              {t("tl.presets.saveBtn")}
            </button>
          </div>
        </div>

        <div class="ui-col menu-section">
          <div class="menu-section-title">{t("tl.more.analysisTools")}</div>
          <div class="menu-btn-grid">
            {toolBtns.map(([id, labelKey, run, titleKey]) => (
              <button
                key={id}
                type="button"
                id={id}
                title={titleKey ? t(titleKey) : undefined}
                onClick={run}
              >
                {t(labelKey)}
              </button>
            ))}
            {store.registry.getToolbarActions("more").map((act) => (
              <button
                key={act.id}
                type="button"
                aria-pressed={act.active?.()}
                title={act.tooltip?.()}
                onClick={closeAnd(() => void act.run())}
              >
                {act.label()}
              </button>
            ))}
          </div>
        </div>

        <div class="ui-col menu-section">
          <div class="menu-section-title">{t("tl.more.prefs")}</div>
          <div class="ui-row menu-row-inline">
            <select
              id="theme-select"
              aria-label="Theme"
              title={t("theme.title")}
              value={store.themeManager.getPreference()}
              onChange={(e) =>
                store.setThemePreference((e.target as HTMLSelectElement).value as ThemePreference)
              }
            >
              {(
                [
                  ["auto", "theme.auto"],
                  ["dark", "theme.dark"],
                  ["light", "theme.light"],
                  ["hc-dark", "theme.hcDark"],
                  ["hc-light", "theme.hcLight"],
                ] as const satisfies ReadonlyArray<[ThemePreference, TKey]>
              ).map(([val, key]) => (
                <option key={val} value={val}>
                  {t(key)}
                </option>
              ))}
            </select>
            <button
              type="button"
              class="mini-btn"
              title={t("nav.langToggle")}
              onClick={store.toggleLanguage}
            >
              {getLocale() === "zh-CN" ? "EN" : "中文"}
            </button>
            <button
              type="button"
              id="help-btn"
              class="mini-btn"
              title={t("tl.help.title")}
              onClick={closeAnd(() => {
                store.helpOpen.value = true;
              })}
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
      onClose={store.closePopovers}
    >
      <div id="events-list" class="ui-col popover-body">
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
                  class="event-row mono"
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

const HelpGrid = ({ items }: { items: readonly ShortcutHelpItem[] }) => (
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
          <div class="ui-col modal-card" role="dialog" aria-labelledby="help-title">
            <div class="ui-row modal-header">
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
                <KitIcon path={KIT_ICONS.close} size={13} class="icon" strokeWidth={1.5} />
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
