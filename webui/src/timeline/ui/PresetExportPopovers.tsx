/**
 * Presets and Export CSV popovers.
 */

import { useEffect, useRef, useState } from "preact/hooks";
import { t } from "../../i18n";
import { KIT_ICONS, KitIcon } from "../../kit/ui";
import {
  defaultExportFilename,
  defaultExportRangeMode,
  type ExportRangeMode,
  resolveTimeBoundsNs,
  saveExportViaHostOrBrowser,
} from "../exportCsv";
import { spanSeconds } from "../math";
import { isSeriesVisible, nowSeconds } from "../state";
import type { TimelineStore } from "../store";
import { AnchoredPopover } from "./Popovers";

const EDIT_PATH = "M11.5 2.5l2 2-7.5 7.5-2.5.5.5-2.5z";
type TKey = Parameters<typeof t>[0];

export function PresetPopover({ store }: { store: TimelineStore }) {
  const snap = store.presets.value;
  const [newName, setNewName] = useState(
    store.presetFocusSave.value ? (store.state.activePresetName ?? "") : "",
  );
  const [renaming, setRenaming] = useState<string | null>(null);
  const [renameVal, setRenameVal] = useState("");
  const newInputRef = useRef<HTMLInputElement>(null);
  const renameRef = useRef<HTMLInputElement>(null);

  useEffect(() => {
    if (store.presetFocusSave.value) {
      newInputRef.current?.focus();
      newInputRef.current?.select();
    }
  }, [store.presetFocusSave.value]);
  useEffect(() => {
    if (renaming) {
      renameRef.current?.focus();
      renameRef.current?.select();
    }
  }, [renaming]);

  const ws = store.state.workspace?.replace(/\/$/, "");
  const sourceLabel = snap.sourcePath
    ? ws && snap.sourcePath.startsWith(`${ws}/`)
      ? snap.sourcePath.slice(ws.length + 1)
      : snap.sourcePath
    : store.state.workspace
      ? ""
      : t("tl.presets.sourceGlobal");

  return (
    <AnchoredPopover
      id="preset-popover"
      className="preset-popover"
      anchorId="more-menu-btn"
      alignRight
      title={t("tl.presets.heading")}
      onClose={store.closePopovers}
    >
      {sourceLabel && (
        <div
          id="preset-source-path"
          class="trunc muted mono preset-source-path"
          title={snap.sourcePath ?? ""}
        >
          {sourceLabel}
        </div>
      )}
      <div id="preset-list" class="ui-col popover-body" style="max-height:280px;gap:2px">
        {snap.presets.length === 0 ? (
          <div class="drawer-empty">{t("tl.presets.empty")}</div>
        ) : (
          snap.presets.map((p) => (
            <div
              key={p.name}
              class={`ui-row preset-row${p.name === snap.activePreset ? " is-active" : ""}`}
            >
              {renaming === p.name ? (
                <input
                  ref={renameRef}
                  type="text"
                  style="flex:1;min-width:0;height:24px"
                  value={renameVal}
                  onInput={(e) => setRenameVal((e.target as HTMLInputElement).value)}
                  onKeyDown={(e) => {
                    if (e.key === "Enter") {
                      e.preventDefault();
                      setRenaming(null);
                      void store.presetController.renamePreset(p.name, renameVal);
                    } else if (e.key === "Escape") {
                      e.preventDefault();
                      setRenaming(null);
                    }
                  }}
                  onBlur={() => {
                    setRenaming(null);
                    void store.presetController.renamePreset(p.name, renameVal);
                  }}
                />
              ) : (
                <>
                  <button
                    type="button"
                    class="preset-row-main"
                    title={t("tl.presets.loadTitle", { name: p.name })}
                    onClick={() => void store.presetController.applyPreset(p, true)}
                  >
                    <span class="trunc preset-row-name">{p.name}</span>
                    <span class="muted mono" style="font-size:11px;flex-shrink:0">
                      {`${p.signals.length} sig${p.rateHz !== null ? ` · ${p.rateHz}Hz` : ""}`}
                    </span>
                  </button>
                  <button
                    type="button"
                    class="mini-btn preset-row-act"
                    title={t("tl.presets.appendTitle", { name: p.name })}
                    onClick={() => void store.presetController.applyPreset(p, false)}
                  >
                    +
                  </button>
                  <button
                    type="button"
                    class="mini-btn preset-row-act"
                    title={t("tl.presets.renameTitle", { name: p.name })}
                    onClick={() => {
                      setRenaming(p.name);
                      setRenameVal(p.name);
                    }}
                  >
                    <KitIcon path={EDIT_PATH} size={12} />
                  </button>
                  <button
                    type="button"
                    class="mini-btn preset-row-act danger-hover"
                    title={t("tl.presets.deleteTitle", { name: p.name })}
                    onClick={() => void store.presetController.deletePreset(p.name)}
                  >
                    <KitIcon path={KIT_ICONS.trash} size={12} />
                  </button>
                </>
              )}
            </div>
          ))
        )}
      </div>
      <form
        id="preset-save-form"
        class="ui-row preset-save-row"
        onSubmit={(e) => {
          e.preventDefault();
          void store.presetController.savePresetAs(newName).then(() => setNewName(""));
        }}
      >
        <input
          ref={newInputRef}
          id="preset-new-name"
          type="text"
          style="flex:1;min-width:0;height:24px;font-size:12px"
          placeholder={t("tl.presets.saveAs")}
          autocomplete="off"
          spellcheck={false}
          value={newName}
          onInput={(e) => setNewName((e.target as HTMLInputElement).value)}
        />
        <button type="submit" class="mini-btn btn-primary">
          {t("tl.presets.saveBtn")}
        </button>
      </form>
    </AnchoredPopover>
  );
}

export function ExportPopover({ store }: { store: TimelineStore }) {
  const { state } = store;
  const hasCursors = state.cursorA !== null && state.cursorB !== null;
  const pref = store.exportPreferredRange.value;
  const initial: ExportRangeMode =
    pref === "cursors" && hasCursors
      ? "cursors"
      : pref && pref !== "cursors"
        ? pref
        : defaultExportRangeMode(state);
  const visCount = state.series.filter((s) => isSeriesVisible(state, s)).length;

  const [mode, setMode] = useState<ExportRangeMode>(initial);
  const [visibleOnly, setVisibleOnly] = useState(visCount > 0);
  const [zoh, setZoh] = useState(visCount > 1);
  const [relativeTime, setRelativeTime] = useState(true);
  const [filename, setFilename] = useState(() =>
    defaultExportFilename(state.activePresetName, "csv"),
  );
  const fileRef = useRef<HTMLInputElement>(null);
  useEffect(() => {
    fileRef.current?.focus();
    fileRef.current?.select();
  }, []);

  const submit = async () => {
    const selected = visibleOnly
      ? state.series.filter((s) => isSeriesVisible(state, s))
      : state.series;
    if (!selected.length) return store.setMeasureText(t("tl.export.noSignals"));
    const raw = filename.trim() || defaultExportFilename(state.activePresetName, "csv");
    const finalName = raw.endsWith(".csv") ? raw : `${raw}.csv`;
    const bounds = resolveTimeBoundsNs(mode, state, nowSeconds(state));
    store.closePopovers();
    store.setMeasureText(t("tl.export.preparing", { filename: finalName }));
    const res = await saveExportViaHostOrBrowser({
      kind: "csv",
      defaultFilename: finalName,
      params: { zoh, relativeTime, seriesIds: selected.map((s) => s.seriesId), ...bounds },
    });
    store.setMeasureText(
      res.cancelled
        ? t("tl.export.cancelled")
        : res.ok
          ? (res.message ?? t("tl.export.done", { filename: finalName }))
          : t("tl.export.failed", { error: res.message ?? t("tl.export.unknownError") }),
    );
  };

  const ranges: ReadonlyArray<[ExportRangeMode, TKey, string, boolean?]> = [
    [
      "cursors",
      "tl.export.rangeCursors",
      hasCursors
        ? `(${Math.abs(state.cursorB! - state.cursorA!).toFixed(3)} s)`
        : t("tl.export.placeAB"),
      !hasCursors,
    ],
    ["visible", "tl.export.rangeVisible", `(${spanSeconds(state.division).toFixed(3)} s)`],
    ["all", "tl.export.rangeAll", t("tl.export.rangeAllMeta")],
  ];

  return (
    <AnchoredPopover
      id="export-popover"
      className="export-popover"
      anchorId="more-menu-btn"
      alignRight
      title={t("tl.export.heading")}
      onClose={store.closePopovers}
    >
      <form
        id="export-form"
        class="ui-col popover-body"
        style="padding:8px 10px;gap:6px"
        onSubmit={(e) => {
          e.preventDefault();
          void submit();
        }}
      >
        <div class="export-section-title">{t("tl.export.timeRange")}</div>
        {ranges.map(([val, labelKey, meta, disabled]) => (
          <label key={val} class="ui-check export-radio-row">
            <input
              type="radio"
              name="exp-range"
              value={val}
              disabled={disabled}
              checked={mode === val}
              onChange={() => setMode(val)}
            />
            <span>{t(labelKey)}</span>
            <span class="muted mono" style="font-size:11px">
              {meta}
            </span>
          </label>
        ))}

        <div class="export-section-title">{t("tl.export.signalsAlign")}</div>
        <label class="ui-check">
          <input
            type="checkbox"
            checked={visibleOnly}
            onChange={(e) => setVisibleOnly((e.target as HTMLInputElement).checked)}
          />
          <span>{t("tl.export.visibleOnly")}</span>
        </label>
        <div class="ui-row" style="gap:14px;padding-left:2px">
          {(
            [
              [false, "tl.export.sparse"],
              [true, "tl.export.zoh"],
            ] as const satisfies ReadonlyArray<[boolean, TKey]>
          ).map(([v, key]) => (
            <label key={key} class="ui-check export-radio-row">
              <input type="radio" name="exp-align" checked={zoh === v} onChange={() => setZoh(v)} />
              <span>{t(key)}</span>
            </label>
          ))}
        </div>
        <label class="ui-check">
          <input
            type="checkbox"
            checked={relativeTime}
            onChange={(e) => setRelativeTime((e.target as HTMLInputElement).checked)}
          />
          <span>{t("tl.export.relativeTime")}</span>
        </label>
        <label class="ui-col muted" style="gap:3px;margin-top:4px;font-size:11.5px">
          <span>{t("tl.export.filename")}</span>
          <input
            ref={fileRef}
            id="exp-filename"
            type="text"
            class="mono"
            style="width:100%;height:24px;font-size:12px"
            autocomplete="off"
            spellcheck={false}
            value={filename}
            onInput={(e) => setFilename((e.target as HTMLInputElement).value)}
          />
        </label>
        <div class="ui-row" style="margin-top:4px">
          <span class="spacer" />
          <button type="submit" class="btn-primary">
            {t("tl.export.save")}
          </button>
        </div>
      </form>
    </AnchoredPopover>
  );
}
