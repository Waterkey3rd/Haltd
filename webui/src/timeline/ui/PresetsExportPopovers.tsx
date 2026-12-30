/**
 * Declarative Timeline Presets and Export CSV popovers.
 */

import { useEffect, useRef, useState } from "preact/hooks";
import { t } from "../../i18n";
import { KitIcon } from "../../kit/ui";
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
import { AnchoredPopover } from "./AnchoredPopover";

const EDIT_PATH = "M11.5 2.5l2 2-7.5 7.5-2.5.5.5-2.5z";
const TRASH_PATH = "M3.5 4.5h9M6 4.5V3h4v1.5M5 4.5l.5 8h5l.5-8";

function PresetRenameInput({
  initial,
  onCommit,
  onCancel,
}: {
  initial: string;
  onCommit: (next: string) => void;
  onCancel: () => void;
}) {
  const [val, setVal] = useState(initial);
  const ref = useRef<HTMLInputElement>(null);
  useEffect(() => {
    ref.current?.focus();
    ref.current?.select();
  }, []);
  return (
    <input
      ref={ref}
      type="text"
      class="preset-rename-input"
      value={val}
      onInput={(e) => setVal((e.target as HTMLInputElement).value)}
      onKeyDown={(e) => {
        if (e.key === "Enter") {
          e.preventDefault();
          onCommit(val);
        } else if (e.key === "Escape") {
          e.preventDefault();
          onCancel();
        }
      }}
      onBlur={() => onCommit(val)}
    />
  );
}

export function PresetPopover({ store }: { store: TimelineStore }) {
  const snap = store.presets.value;
  const [newName, setNewName] = useState(
    store.presetFocusSave.value ? (store.state.activePresetName ?? "") : "",
  );
  const [renaming, setRenaming] = useState<string | null>(null);
  const newInputRef = useRef<HTMLInputElement>(null);

  useEffect(() => {
    if (store.presetFocusSave.value) {
      newInputRef.current?.focus();
      newInputRef.current?.select();
    }
  }, [store.presetFocusSave.value]);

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
      onClose={() => store.closePopovers()}
    >
      {sourceLabel && (
        <div id="preset-source-path" class="preset-source-path mono" title={snap.sourcePath ?? ""}>
          {sourceLabel}
        </div>
      )}
      <div id="preset-list" class="popover-body preset-list">
        {snap.presets.length === 0 ? (
          <div class="drawer-empty">{t("tl.presets.empty")}</div>
        ) : (
          snap.presets.map((preset) => {
            const active = preset.name === snap.activePreset;
            if (renaming === preset.name) {
              return (
                <div key={preset.name} class={`preset-row${active ? " is-active" : ""}`}>
                  <PresetRenameInput
                    initial={preset.name}
                    onCommit={(next) => {
                      setRenaming(null);
                      void store.presetController.renamePreset(preset.name, next);
                    }}
                    onCancel={() => setRenaming(null)}
                  />
                </div>
              );
            }
            return (
              <div key={preset.name} class={`preset-row${active ? " is-active" : ""}`}>
                <button
                  type="button"
                  class="preset-row-main"
                  title={t("tl.presets.loadTitle", { name: preset.name })}
                  onClick={() => void store.presetController.applyPreset(preset, true)}
                >
                  <span class="preset-row-name">{preset.name}</span>
                  <span class="preset-row-meta">
                    {`${preset.signals.length} sig${preset.rateHz !== null ? ` · ${preset.rateHz}Hz` : ""}`}
                  </span>
                </button>
                <button
                  type="button"
                  class="mini-btn preset-row-act"
                  title={t("tl.presets.appendTitle", { name: preset.name })}
                  onClick={(e) => {
                    e.stopPropagation();
                    void store.presetController.applyPreset(preset, false);
                  }}
                >
                  +
                </button>
                <button
                  type="button"
                  class="mini-btn preset-row-act"
                  title={t("tl.presets.renameTitle", { name: preset.name })}
                  onClick={(e) => {
                    e.stopPropagation();
                    setRenaming(preset.name);
                  }}
                >
                  <KitIcon path={EDIT_PATH} size={12} />
                </button>
                <button
                  type="button"
                  class="mini-btn preset-row-act danger-hover"
                  title={t("tl.presets.deleteTitle", { name: preset.name })}
                  onClick={(e) => {
                    e.stopPropagation();
                    void store.presetController.deletePreset(preset.name);
                  }}
                >
                  <KitIcon path={TRASH_PATH} size={12} />
                </button>
              </div>
            );
          })
        )}
      </div>
      <form
        id="preset-save-form"
        class="preset-save-row"
        onSubmit={(e) => {
          e.preventDefault();
          void store.presetController.savePresetAs(newName).then(() => setNewName(""));
        }}
      >
        <input
          ref={newInputRef}
          id="preset-new-name"
          type="text"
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
  const initialMode: ExportRangeMode =
    pref === "cursors" && hasCursors
      ? "cursors"
      : pref && pref !== "cursors"
        ? pref
        : defaultExportRangeMode(state);
  const visibleCount = state.series.filter((s) => isSeriesVisible(state, s)).length;

  const [mode, setMode] = useState<ExportRangeMode>(initialMode);
  const [visibleOnly, setVisibleOnly] = useState(visibleCount > 0);
  const [zoh, setZoh] = useState(visibleCount > 1);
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
    if (selected.length === 0) return store.setMeasureText(t("tl.export.noSignals"));
    const rawName = filename.trim() || defaultExportFilename(state.activePresetName, "csv");
    const finalName = rawName.endsWith(".csv") ? rawName : `${rawName}.csv`;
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

  return (
    <AnchoredPopover
      id="export-popover"
      className="export-popover"
      anchorId="more-menu-btn"
      alignRight
      title={t("tl.export.heading")}
      onClose={() => store.closePopovers()}
    >
      <form
        id="export-form"
        class="popover-body export-form"
        onSubmit={(e) => {
          e.preventDefault();
          void submit();
        }}
      >
        <div class="export-section-title">{t("tl.export.timeRange")}</div>
        <label class="export-radio-row">
          <input
            type="radio"
            name="exp-range"
            value="cursors"
            disabled={!hasCursors}
            checked={mode === "cursors"}
            onChange={() => setMode("cursors")}
          />
          <span>{t("tl.export.rangeCursors")}</span>
          <span class="export-meta">
            {hasCursors
              ? `(${Math.abs(state.cursorB! - state.cursorA!).toFixed(3)} s)`
              : t("tl.export.placeAB")}
          </span>
        </label>
        <label class="export-radio-row">
          <input
            type="radio"
            name="exp-range"
            value="visible"
            checked={mode === "visible"}
            onChange={() => setMode("visible")}
          />
          <span>{t("tl.export.rangeVisible")}</span>
          <span class="export-meta">({spanSeconds(state.division).toFixed(3)} s)</span>
        </label>
        <label class="export-radio-row">
          <input
            type="radio"
            name="exp-range"
            value="all"
            checked={mode === "all"}
            onChange={() => setMode("all")}
          />
          <span>{t("tl.export.rangeAll")}</span>
          <span class="export-meta">{t("tl.export.rangeAllMeta")}</span>
        </label>

        <div class="export-section-title">{t("tl.export.signalsAlign")}</div>
        <label class="export-check-row">
          <input
            type="checkbox"
            checked={visibleOnly}
            onChange={(e) => setVisibleOnly((e.target as HTMLInputElement).checked)}
          />
          <span>{t("tl.export.visibleOnly")}</span>
        </label>
        <div class="export-inline-radios">
          <label class="export-radio-row">
            <input type="radio" name="exp-align" checked={!zoh} onChange={() => setZoh(false)} />
            <span>{t("tl.export.sparse")}</span>
          </label>
          <label class="export-radio-row">
            <input type="radio" name="exp-align" checked={zoh} onChange={() => setZoh(true)} />
            <span>{t("tl.export.zoh")}</span>
          </label>
        </div>
        <label class="export-check-row">
          <input
            type="checkbox"
            checked={relativeTime}
            onChange={(e) => setRelativeTime((e.target as HTMLInputElement).checked)}
          />
          <span>{t("tl.export.relativeTime")}</span>
        </label>

        <label class="export-file-row">
          <span>{t("tl.export.filename")}</span>
          <input
            ref={fileRef}
            id="exp-filename"
            type="text"
            autocomplete="off"
            spellcheck={false}
            value={filename}
            onInput={(e) => setFilename((e.target as HTMLInputElement).value)}
          />
        </label>
        <div class="export-actions">
          <span class="spacer" />
          <button type="submit" class="btn-primary">
            {t("tl.export.save")}
          </button>
        </div>
      </form>
    </AnchoredPopover>
  );
}
