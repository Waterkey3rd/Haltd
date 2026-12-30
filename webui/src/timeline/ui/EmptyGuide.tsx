/**
 * Actionable Empty State guide shown when no signals are active on the Timeline.
 */

import { t } from "../../i18n";
import type { TimelineStore } from "../store";

export function EmptyGuide({ store, hidden }: { store: TimelineStore; hidden: boolean }) {
  const runs = store.runs.value;
  const presetList = store.presets.value.presets;

  return (
    <div id="empty" hidden={hidden}>
      <div class="empty-card">
        <div class="empty-header">
          <div class="empty-icon">
            <svg
              width="24"
              height="24"
              viewBox="0 0 24 24"
              fill="none"
              stroke="currentColor"
              stroke-width="1.8"
              stroke-linecap="round"
              stroke-linejoin="round"
              aria-hidden="true"
            >
              <polyline points="2 14 6 14 9 5 13 19 16 11 19 11 22 14" />
            </svg>
          </div>
          <div>
            <h3>{t("tl.empty.heading")}</h3>
            <p id="empty-status-hint">{t("tl.empty.body")}</p>
          </div>
        </div>
        <div class="empty-paths">
          <button
            type="button"
            id="empty-focus-expr"
            class="empty-path-card is-primary"
            onClick={() => store.focusExprInput()}
          >
            <strong>{t("tl.empty.pathLiveTitle")}</strong>
            <span>{t("tl.empty.pathLiveDesc")}</span>
          </button>
          <button
            type="button"
            id="empty-open-rtt"
            class="empty-path-card"
            onClick={() => store.toggleDrawer("rtt")}
          >
            <strong>{t("tl.empty.pathStreamTitle")}</strong>
            <span>{t("tl.empty.pathStreamDesc")}</span>
          </button>
          <button
            type="button"
            id="empty-open-presets"
            class="empty-path-card"
            onClick={() => store.openPopover("presets")}
          >
            <strong>{t("tl.empty.pathPresetTitle")}</strong>
            <span>{t("tl.empty.pathPresetDesc")}</span>
          </button>
        </div>
        {runs.length > 0 && (
          <div id="empty-runs" class="empty-runs">
            <div class="empty-section-title">{t("tl.empty.recentRuns")}</div>
            <div class="empty-run-chips">
              {runs.slice(0, 4).map((run) => {
                const date = run.modifiedUnixMs
                  ? new Date(run.modifiedUnixMs).toLocaleTimeString([], {
                      hour: "2-digit",
                      minute: "2-digit",
                    })
                  : "";
                return (
                  <button
                    key={run.dir}
                    type="button"
                    class="empty-run-chip"
                    title={run.dir}
                    onClick={() => void store.recordingUi.openRecordingSource(run.dir)}
                  >
                    <span class="mono">{run.runId.slice(-8)}</span>
                    <span class="empty-run-meta">{date}</span>
                  </button>
                );
              })}
            </div>
          </div>
        )}
        {presetList.length > 0 && (
          <div id="empty-presets" class="empty-presets">
            <span class="empty-presets-label">{t("tl.presets.workspaceLabel")}</span>
            {presetList.slice(0, 8).map((preset) => (
              <button
                key={preset.name}
                type="button"
                class="mini-btn empty-preset-chip"
                onClick={() => void store.presetController.applyPreset(preset, true)}
              >
                {`${preset.name} (${preset.signals.length}${preset.rateHz !== null ? ` · ${preset.rateHz} Hz` : ""})`}
              </button>
            ))}
          </div>
        )}
        <div class="empty-shortcuts">
          <span>
            <kbd>⌘K</kbd> <span>{t("tl.empty.kbdCmd")}</span>
          </span>
          <span>
            <kbd>Wheel</kbd> <span>{t("tl.empty.kbdScroll")}</span>
          </span>
          <span>
            <kbd>Ctrl+Wheel</kbd> <span>{t("tl.empty.kbdZoom")}</span>
          </span>
          <span>
            <kbd>Ctrl+Drag</kbd> <span>{t("tl.empty.kbdBox")}</span>
          </span>
          <span>
            <kbd>A</kbd>/<kbd>B</kbd> <span>{t("tl.empty.kbdMeasure")}</span>
          </span>
        </div>
      </div>
    </div>
  );
}
