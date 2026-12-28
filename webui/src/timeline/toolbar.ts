import type { Client, TimelineEvent } from "../client";
import { getLocale, t } from "../i18n";
import type { ThemeManager, ThemePreference } from "../theme";
import { eventKindInfo } from "./cursors";
import { defaultExportFilename, saveExportViaHostOrBrowser } from "./exportCsv";
import { KEYBOARD_HELP, MOUSE_HELP } from "./keymap";
import { FOLLOW_LAG_S, formatSeconds, spanSeconds, stepDivision } from "./math";
import { requestControl } from "./previewControl";
import {
  addPreviewExpr,
  draftSignals,
  editDraft,
  pinPreviewCursors,
  previewMessage,
  togglePreviewRecord,
} from "./previewDraft";
import { LEGEND_WIDTH_KEY, nowSeconds, saveExprHistory, type TimelineState } from "./state";

export interface RateReply {
  rateHz: number;
  maxHz: number;
}

export interface ToolbarCallbacks {
  loadSeries: () => Promise<void>;
  refresh: () => Promise<void>;
  rebuild: () => void;
  fitAllHistory: () => void;
  resizeAll: () => void;
  clearCursors: () => void;
  zoomToRange: (a: number, b: number) => void;
  onFilterChanged: () => void;
  onAppearanceChanged: () => void;
  onDrawerOpened: (tab: "rtt" | "cursors" | "fft") => void;
  onOpenExport?: () => void;
  onRateChanged?: () => void;
  onSelectSource?: (target: string) => void;
  onSaveRolling?: () => void;
  onRecordingStopped?: (info: {
    path: string;
    startedNs?: number;
    samples: number;
    dropped?: number;
  }) => void;
}

const byId = <T extends HTMLElement>(id: string) => document.getElementById(id) as T | null;

export function syncDivisionControls(state: TimelineState): void {
  const select = byId<HTMLSelectElement>("division");
  const label = byId("span-label");
  if (select) select.value = String(state.division);
  if (label) label.textContent = formatSeconds(spanSeconds(state.division));
}

export function syncFollowButton(state: TimelineState): void {
  const button = byId<HTMLButtonElement>("follow");
  if (!button) return;
  if (state.followLive) {
    button.textContent = t("tl.follow.following");
    button.title = t("tl.follow.title");
  } else {
    const lag = Math.max(0, nowSeconds(state) - state.viewEnd);
    const paused = t("tl.follow.paused");
    button.textContent = paused;
    button.title =
      lag > 0.05
        ? `${t("tl.follow.title")} (${paused} -${formatSeconds(lag)})`
        : t("tl.follow.title");
  }
  button.setAttribute("aria-pressed", String(state.followLive));
}

export function stopFollowing(state: TimelineState): void {
  if (state.followLive) {
    state.viewEnd = nowSeconds(state) - FOLLOW_LAG_S;
  }
  state.followLive = false;
  state.clockPll.reset();
  syncFollowButton(state);
}

const RATE_PRESETS_HZ = [
  100_000, 50_000, 20_000, 10_000, 6_250, 5_000, 2_500, 2_000, 1_000, 500, 200, 100, 50, 20, 10,
] as const;

export function formatRateHz(hz: number): string {
  if (hz <= 0) return t("tl.sample.off");
  if (hz >= 1000) {
    const khz = hz / 1000;
    const text = Number.isInteger(khz) ? String(khz) : Number(khz.toFixed(2)).toString();
    return `${text} kHz`;
  }
  return `${hz} Hz`;
}

export function buildRateOptions(
  maxHz: number,
  currentHz: number,
): Array<{ value: number; label: string }> {
  const cap = Math.max(1, Math.floor(maxHz || 1000));
  const values = new Set<number>(RATE_PRESETS_HZ.filter((hz) => hz <= cap));
  if (cap > 0) values.add(cap);
  if (currentHz > 0) values.add(currentHz);
  const sorted = [...values].sort((a, b) => b - a);
  return [
    { value: 0, label: t("tl.sample.off") },
    ...sorted.map((value) => ({ value, label: formatRateHz(value) })),
  ];
}

export function showRate(rate: RateReply, state?: TimelineState): void {
  if (state) {
    state.sampleRateHz = rate.rateHz;
  }
  const select = byId<HTMLSelectElement>("rate");
  if (!select) return;
  const options = buildRateOptions(rate.maxHz, rate.rateHz);
  const signature = `${getLocale()}|${options.map((o) => o.value).join(",")}`;
  if (select.dataset.rateSig !== signature) {
    select.replaceChildren(...options.map((o) => new Option(o.label, String(o.value))));
    select.dataset.rateSig = signature;
  }
  select.value = String(rate.rateHz);
  select.title = t("tl.sample.titleMax", { max: formatRateHz(rate.maxHz) });
  select.classList.toggle("off", rate.rateHz === 0);
}

export function formatRecordLabel(elapsedSec: number): string {
  const total = Math.max(0, Math.floor(elapsedSec));
  const mm = String(Math.floor(total / 60)).padStart(2, "0");
  const ss = String(total % 60).padStart(2, "0");
  return `${mm}:${ss}`;
}

export function syncRecordButton(state: TimelineState, active: boolean): void {
  state.recording = active;
  const button = byId<HTMLButtonElement>("record");
  if (!button) return;
  if (!active) {
    const idleLabel = t("tl.record.label");
    if (button.classList.contains("active") || button.textContent !== idleLabel) {
      button.classList.remove("active");
      button.textContent = idleLabel;
    }
    button.title = t("tl.record.title");
    return;
  }
  const elapsed =
    state.recordingStartedAt !== null
      ? Math.max(0, nowSeconds(state) - state.recordingStartedAt)
      : 0;
  const timeText = formatRecordLabel(elapsed);
  const pts =
    state.recordingSamples >= 1000
      ? `${(state.recordingSamples / 1000).toFixed(1)}k`
      : String(Math.max(0, state.recordingSamples));
  button.title = t("tl.record.activeTitle", { time: timeText, pts });
  if (!button.classList.contains("active")) {
    const dot = document.createElement("span");
    dot.className = "rec-dot-pulse";
    const lbl = document.createElement("span");
    lbl.className = "rec-btn-text";
    lbl.textContent = timeText;
    button.replaceChildren(dot, lbl);
    button.classList.add("active");
  } else {
    const lbl = button.querySelector(".rec-btn-text");
    if (lbl && lbl.textContent !== timeText) {
      lbl.textContent = timeText;
    }
  }
}

export function setConnectionStatus(
  text: string,
  status: "connected" | "disconnected" | "reconnecting",
): void {
  const conn = byId("connection");
  if (!conn) return;
  const dot = document.createElement("span");
  dot.className = `status-dot ${
    status === "connected" ? "connected" : status === "disconnected" ? "disconnected" : ""
  }`;
  conn.replaceChildren(dot, document.createTextNode(text));
}

export function updateSuggestions(state: TimelineState): void {
  const exprList = byId<HTMLDataListElement>("expr-suggestions");
  const mode = byId<HTMLSelectElement>("mode")?.value;
  if (exprList) {
    const items = mode === "rtt" ? state.rttSignals.map((s) => s.name) : state.exprHistory;
    exprList.replaceChildren(...items.map((val) => new Option(val, val)));
  }

  const groupList = byId<HTMLDataListElement>("group-suggestions");
  if (groupList) {
    const groupNames = [
      ...new Set(state.series.map((s) => s.group).filter((g): g is string => Boolean(g))),
    ];
    groupList.replaceChildren(...groupNames.map((g) => new Option(g, g)));
  }
}

export function updateEventsUi(
  state: TimelineState,
  onJumpToEvent: (ev: TimelineEvent) => void,
): void {
  const notable = state.allEvents.filter(
    (e) => e.kind === 1 || e.kind === 3 || e.kind === 4 || e.kind === 6 || e.kind === 7,
  );
  const btn = byId<HTMLButtonElement>("events-btn");
  if (btn) btn.textContent = t("tl.events.btn", { count: notable.length });

  const list = byId("events-list");
  if (!list) return;
  if (notable.length === 0) {
    const empty = document.createElement("div");
    empty.className = "drawer-empty";
    empty.textContent = t("tl.events.empty");
    list.replaceChildren(empty);
    return;
  }
  list.replaceChildren(
    ...notable
      .slice()
      .reverse()
      .slice(0, 60)
      .map((ev) => {
        const info = eventKindInfo(state, ev.kind);
        const row = document.createElement("div");
        row.className = "event-row";
        row.title = t("tl.events.jumpTitle");
        const tag = document.createElement("span");
        tag.className = `event-tag ${info.cls}`;
        tag.textContent = info.label;
        const time = document.createElement("span");
        time.textContent = `t = ${ev.t.toFixed(4)} s`;
        row.append(tag, time);
        row.onclick = () => onJumpToEvent(ev);
        return row;
      }),
  );
}

export function exportVisibleCsv(client: Client, state: TimelineState): Promise<void> {
  const end = state.followLive ? nowSeconds(state) : state.viewEnd;
  const span = spanSeconds(state.division);
  const measureEl = byId("measure");
  return client
    .call<{ path: string; rows: number }>("record.export", {
      format: "csv",
      seriesIds: state.series.map((item) => item.seriesId),
      t0: Math.round((end - span) * 1e9),
      t1: Math.round(end * 1e9),
    })
    .then((result) => {
      if (measureEl) {
        measureEl.textContent = t("tl.export.wroteRows", { rows: result.rows, path: result.path });
      }
    })
    .catch((error) => {
      if (measureEl) measureEl.textContent = String(error);
    });
}

export function exportPngSnapshot(state: TimelineState): void {
  const measureEl = byId("measure");
  const activeTracks = state.tracks.filter(
    (g) => !(state.groupYScales.get(g.name)?.collapsed ?? false),
  );
  if (activeTracks.length === 0) {
    if (measureEl) measureEl.textContent = t("tl.snapshot.empty");
    return;
  }
  const dpr = devicePixelRatio || 1;
  const pad = Math.round(16 * dpr);
  const headerH = Math.round(36 * dpr);
  const trackTitleH = Math.round(22 * dpr);
  const width = Math.max(...activeTracks.map((g) => g.plot.ctx.canvas.width)) + pad * 2;
  const plotsH = activeTracks.reduce(
    (sum, g) => sum + g.plot.ctx.canvas.height + trackTitleH + Math.round(8 * dpr),
    0,
  );
  const height = headerH + plotsH + pad * 2;

  const out = document.createElement("canvas");
  out.width = width;
  out.height = height;
  const ctx = out.getContext("2d");
  if (!ctx) return;

  ctx.fillStyle = state.canvasTheme.bg;
  ctx.fillRect(0, 0, width, height);

  ctx.fillStyle = state.canvasTheme.axisStroke;
  ctx.font = `bold ${Math.round(13 * dpr)}px system-ui, sans-serif`;
  const statusText = byId("connection")?.textContent ?? "Haltd Timeline";
  const measureText = measureEl?.textContent ?? "";
  ctx.fillText(`Haltd Timeline — ${statusText}   ${measureText}`, pad, pad + Math.round(16 * dpr));

  let y = pad + headerH;
  for (const g of activeTracks) {
    ctx.fillStyle = state.canvasTheme.axisStroke;
    ctx.font = `600 ${Math.round(11 * dpr)}px ui-monospace, monospace`;
    const memberSummary = g.members.map((m) => m.name).join(", ");
    ctx.fillText(`${g.name}: ${memberSummary}`, pad, y + Math.round(14 * dpr));
    y += trackTitleH;
    ctx.drawImage(g.plot.ctx.canvas, pad, y);
    ctx.drawImage(g.overlayCanvas, pad, y);
    y += g.plot.ctx.canvas.height + Math.round(8 * dpr);
  }

  const filename = defaultExportFilename(state.activePresetName, "png");
  const dataUrl = out.toDataURL("image/png");
  if (measureEl) measureEl.textContent = t("tl.snapshot.saving", { filename });
  void saveExportViaHostOrBrowser({
    kind: "png",
    defaultFilename: filename,
    dataUrl,
  }).then((res) => {
    if (!measureEl) return;
    if (res.cancelled) {
      measureEl.textContent = t("tl.snapshot.cancelled");
    } else if (res.ok) {
      measureEl.textContent = res.message ?? t("tl.snapshot.saved", { filename });
    } else {
      measureEl.textContent = t("tl.snapshot.failed", {
        error: res.message ?? t("tl.export.unknownError"),
      });
    }
  });
}

export function renderHelpModal(): void {
  const kbdGrid = byId("help-keyboard-grid");
  const mouseGrid = byId("help-mouse-grid");
  if (kbdGrid) {
    kbdGrid.replaceChildren(
      ...KEYBOARD_HELP.flatMap((item) => {
        const keyCell = document.createElement("div");
        const kbd = document.createElement("kbd");
        kbd.textContent = item.keysKey ? t(item.keysKey) : item.keys;
        keyCell.append(kbd);
        const descCell = document.createElement("div");
        descCell.textContent = t(item.descriptionKey);
        return [keyCell, descCell];
      }),
    );
  }
  if (mouseGrid) {
    mouseGrid.replaceChildren(
      ...MOUSE_HELP.flatMap((item) => {
        const keyCell = document.createElement("div");
        const kbd = document.createElement("kbd");
        kbd.textContent = item.keysKey ? t(item.keysKey) : item.keys;
        keyCell.append(kbd);
        const descCell = document.createElement("div");
        descCell.textContent = t(item.descriptionKey);
        return [keyCell, descCell];
      }),
    );
  }
}

export function wireToolbar(
  client: Client,
  state: TimelineState,
  themeManager: ThemeManager,
  callbacks: ToolbarCallbacks,
): void {
  renderHelpModal();

  // Theme selector
  const themeSelect = byId<HTMLSelectElement>("theme-select");
  if (themeSelect) {
    themeSelect.value = themeManager.getPreference();
    themeSelect.addEventListener("change", () => {
      themeManager.setPreference(themeSelect.value as ThemePreference);
    });
  }

  // Add signal form + ELF symbol autocomplete
  let acTimer: number | undefined;
  const exprInput = byId<HTMLInputElement>("expr");
  const modeSelect = byId<HTMLSelectElement>("mode");
  modeSelect?.addEventListener("change", () => updateSuggestions(state));
  exprInput?.addEventListener("input", () => {
    if (acTimer !== undefined) window.clearTimeout(acTimer);
    const query = exprInput.value.trim();
    const mode = modeSelect?.value ?? "auto";
    if (mode === "rtt" || query.length < 2) {
      updateSuggestions(state);
      return;
    }
    acTimer = window.setTimeout(() => {
      void client
        .call<{ items: Array<{ name: string; type: string; address: string }> }>(
          "symbols.complete",
          { query, limit: 40 },
        )
        .then((reply) => {
          const exprList = byId<HTMLDataListElement>("expr-suggestions");
          if (!exprList || (modeSelect?.value ?? "auto") === "rtt") return;
          const seen = new Set<string>();
          const options: HTMLOptionElement[] = [];
          for (const item of reply.items ?? []) {
            if (!seen.has(item.name)) {
              seen.add(item.name);
              const opt = new Option(`${item.name} — ${item.type}`, item.name);
              options.push(opt);
            }
          }
          for (const hist of state.exprHistory) {
            if (!seen.has(hist) && hist.toLowerCase().includes(query.toLowerCase())) {
              seen.add(hist);
              options.push(new Option(hist, hist));
            }
          }
          exprList.replaceChildren(...options);
        })
        .catch(() => updateSuggestions(state));
    }, 120);
  });
  byId<HTMLFormElement>("add")?.addEventListener("submit", async (event) => {
    event.preventDefault();
    const input = byId<HTMLInputElement>("expr");
    if (!input) return;
    const expr = input.value.trim();
    if (!expr) return;
    const mode = byId<HTMLSelectElement>("mode")?.value ?? "auto";
    const group = byId<HTMLInputElement>("group")?.value.trim() ?? "";
    const measureEl = byId("measure");
    try {
      if (client.channel === "preview") {
        await addPreviewExpr(client, state, expr, mode, group || null);
        state.exprHistory = [expr, ...state.exprHistory.filter((item) => item !== expr)].slice(
          0,
          24,
        );
        saveExprHistory(state.exprHistory);
        updateSuggestions(state);
      } else if (mode === "rtt") {
        await client.call("timeline.add", {
          rttSignal: expr,
          ...(group ? { group } : {}),
        });
      } else {
        await client.call("timeline.add", {
          expr,
          mode,
          ...(group ? { group } : {}),
        });
        state.exprHistory = [expr, ...state.exprHistory.filter((item) => item !== expr)].slice(
          0,
          24,
        );
        saveExprHistory(state.exprHistory);
        updateSuggestions(state);
      }
      input.value = "";
      await callbacks.loadSeries();
    } catch (error) {
      if (measureEl) measureEl.textContent = String(error);
    }
  });

  // Rate & Timebase
  byId<HTMLSelectElement>("rate")?.addEventListener("change", async (event) => {
    const rateHz = Number((event.target as HTMLSelectElement).value);
    const measureEl = byId("measure");
    try {
      if (client.channel === "preview") {
        await editDraft(client, state, draftSignals(state), rateHz);
        const rate = await client.call<RateReply>("timeline.rate");
        showRate(state.lastConnectedTarget ? rate : { ...rate, rateHz: state.sampleRateHz }, state);
      } else {
        showRate(await client.call<RateReply>("timeline.setRate", { rateHz }), state);
      }
      await callbacks.loadSeries();
      callbacks.onRateChanged?.();
    } catch (error) {
      if (measureEl) measureEl.textContent = String(error);
      if (client.channel === "preview") {
        (event.target as HTMLSelectElement).value = String(state.sampleRateHz);
      } else {
        showRate(await client.call<RateReply>("timeline.rate"), state);
      }
    }
  });

  byId<HTMLSelectElement>("division")?.addEventListener("change", (event) => {
    state.division = Number((event.target as HTMLSelectElement).value);
    syncDivisionControls(state);
    void callbacks.refresh();
  });

  byId("zoom-in")?.addEventListener("click", () => {
    state.division = stepDivision(state.division, -1);
    syncDivisionControls(state);
    void callbacks.refresh();
  });

  byId("zoom-out")?.addEventListener("click", () => {
    state.division = stepDivision(state.division, 1);
    syncDivisionControls(state);
    void callbacks.refresh();
  });

  // Navigation & Target controls
  byId("pan-left")?.addEventListener("click", () => {
    stopFollowing(state);
    state.viewEnd -= state.division;
    syncFollowButton(state);
    void callbacks.refresh();
  });
  byId("pan-right")?.addEventListener("click", () => {
    stopFollowing(state);
    state.viewEnd = Math.min(nowSeconds(state), state.viewEnd + state.division);
    syncFollowButton(state);
    void callbacks.refresh();
  });
  byId("follow")?.addEventListener("click", () => {
    state.followLive = !state.followLive;
    state.clockPll.reset();
    if (state.followLive) {
      state.viewEnd = nowSeconds(state) - FOLLOW_LAG_S;
    }
    syncFollowButton(state);
    void callbacks.refresh();
  });
  byId("fit-btn")?.addEventListener("click", () => callbacks.fitAllHistory());

  for (const intent of ["halt", "go", "reset"] as const) {
    byId(`target-${intent}`)?.addEventListener("click", async () => {
      if (state.pendingControl || state.requestingControl) return;
      if (intent === "reset" && !window.confirm(t("tl.reset.confirm"))) return;
      const measure = byId("measure");
      state.requestingControl = client.channel === "preview";
      try {
        state.pendingControl = await requestControl(client, intent);
        if (state.pendingControl && measure) {
          measure.textContent = t("tl.preview.pending", { id: state.pendingControl.approvalId });
        }
      } catch (error) {
        if (measure) measure.textContent = String(error);
      } finally {
        state.requestingControl = false;
      }
    });
  }

  // Layout, Bands, Record, Export, Snapshot
  byId("layout-mode")?.addEventListener("click", () => {
    state.splitLanes = !state.splitLanes;
    const btn = byId<HTMLButtonElement>("layout-mode");
    if (btn) {
      btn.textContent = t(state.splitLanes ? "tl.layout.split" : "tl.layout.grouped");
      btn.setAttribute("aria-pressed", String(state.splitLanes));
    }
    callbacks.rebuild();
  });
  byId("toggle-band")?.addEventListener("click", () => {
    state.showBands = !state.showBands;
    byId("toggle-band")?.setAttribute("aria-pressed", String(state.showBands));
    callbacks.onAppearanceChanged();
  });
  byId("preview-pin")?.addEventListener("click", () => {
    void pinPreviewCursors(client, state);
  });
  byId("record")?.addEventListener("click", async () => {
    if (client.channel === "preview") {
      await togglePreviewRecord(client, state, {
        syncRecordButton: (active) => syncRecordButton(state, active),
        syncFollowButton: () => syncFollowButton(state),
        stopFollowing: () => stopFollowing(state),
        loadSeries: callbacks.loadSeries,
        onRecordingStopped: callbacks.onRecordingStopped,
      });
      return;
    }
    const measureEl = byId("measure");
    try {
      if (state.recording) {
        state.recordActionSeq++;
        const result = await client.call<{
          path: string;
          startedNs?: number;
          samples: number;
          dropped?: number;
        }>("record.stop");
        state.recordActionSeq++;
        const endedAt = nowSeconds(state);
        state.lastRecording = {
          path: result.path,
          startedAt:
            typeof result.startedNs === "number"
              ? result.startedNs / 1e9
              : state.recordingStartedAt,
          endedAt,
          samples: result.samples,
          dropped: result.dropped ?? 0,
        };
        state.recordingStartedAt = null;
        if (measureEl) {
          measureEl.textContent = t("tl.rec.savedMsg", {
            samples: result.samples,
            path: result.path,
          });
        }
        syncRecordButton(state, false);
        stopFollowing(state);
        callbacks.onRecordingStopped?.(result);
      } else {
        state.recordActionSeq++;
        await client.call("record.start", state.workspace ? { workspace: state.workspace } : {});
        state.recordActionSeq++;
        state.recordingStartedAt = nowSeconds(state);
        state.recordingSamples = 0;
        state.recordingDropped = 0;
        syncRecordButton(state, true);
      }
    } catch (error) {
      if (measureEl) measureEl.textContent = String(error);
    }
  });
  byId<HTMLSelectElement>("recording-source")?.addEventListener("change", (event) => {
    const val = (event.target as HTMLSelectElement).value || "live";
    callbacks.onSelectSource?.(val);
  });
  byId("save-rolling")?.addEventListener("click", () => {
    callbacks.onSaveRolling?.();
  });
  byId("export")?.addEventListener("click", () => {
    if (callbacks.onOpenExport) {
      callbacks.onOpenExport();
    } else {
      void exportVisibleCsv(client, state);
    }
  });
  byId("snapshot")?.addEventListener("click", () => exportPngSnapshot(state));

  // Filter & batch visibility
  byId<HTMLInputElement>("series-filter")?.addEventListener("input", (event) => {
    state.seriesFilter = (event.target as HTMLInputElement).value;
    callbacks.onFilterChanged();
  });
  byId("btn-show-all")?.addEventListener("click", () => {
    state.soloSeriesId = null;
    state.hidden.clear();
    callbacks.onAppearanceChanged();
  });
  byId("btn-hide-all")?.addEventListener("click", () => {
    state.soloSeriesId = null;
    state.series.forEach((s) => state.hidden.add(s.seriesId));
    callbacks.onAppearanceChanged();
  });
  byId("btn-clear-all")?.addEventListener("click", async () => {
    if (state.series.length > 0 && !window.confirm(t("tl.axis.clearConfirm"))) return;
    state.soloSeriesId = null;
    state.hidden.clear();
    if (client.channel === "preview") {
      try {
        await editDraft(client, state, []);
      } catch (error) {
        return previewMessage(String(error));
      }
    } else {
      await client.call("timeline.clear");
    }
    await callbacks.loadSeries();
  });

  // Cursor panel buttons & bottom drawer tabs
  byId("cursor-clear")?.addEventListener("click", () => callbacks.clearCursors());
  byId("cursor-zoom")?.addEventListener("click", () => {
    if (state.cursorA !== null && state.cursorB !== null) {
      callbacks.zoomToRange(state.cursorA, state.cursorB);
    }
  });

  const drawer = byId("bottom-drawer");
  const rttTab = byId<HTMLButtonElement>("tab-rtt");
  const curTab = byId<HTMLButtonElement>("tab-cursors");
  const fftTab = byId<HTMLButtonElement>("tab-fft");
  const rttPane = byId("drawer-rtt");
  const curPane = byId("drawer-cursors");
  const fftPane = byId("drawer-fft");
  const closeDrawerBtn = byId("drawer-close");

  const openDrawerTab = (tab: "rtt" | "cursors" | "fft" | null) => {
    if (!drawer || !rttTab || !curTab || !rttPane || !curPane) return;
    const same =
      tab !== null &&
      !drawer.hidden &&
      ((tab === "rtt" && !rttPane.hidden) ||
        (tab === "cursors" && !curPane.hidden) ||
        (tab === "fft" && Boolean(fftPane && !fftPane.hidden)));
    const next = same ? null : tab;

    drawer.hidden = next === null;
    drawer.classList.toggle("drawer-tall", next === "fft");
    rttPane.hidden = next !== "rtt";
    curPane.hidden = next !== "cursors";
    if (fftPane) fftPane.hidden = next !== "fft";
    rttTab.setAttribute("aria-pressed", String(next === "rtt"));
    curTab.setAttribute("aria-pressed", String(next === "cursors"));
    fftTab?.setAttribute("aria-pressed", String(next === "fft"));
    if (next !== null) {
      callbacks.onDrawerOpened(next);
    }
    callbacks.resizeAll();
  };

  rttTab?.addEventListener("click", () => openDrawerTab("rtt"));
  curTab?.addEventListener("click", () => openDrawerTab("cursors"));
  fftTab?.addEventListener("click", () => openDrawerTab("fft"));
  closeDrawerBtn?.addEventListener("click", () => openDrawerTab(null));

  // Legend column width resizer
  const legendResizer = byId("legend-resizer");
  const root = document.documentElement;
  try {
    const saved = Number(localStorage.getItem(LEGEND_WIDTH_KEY));
    if (saved >= 200 && saved <= 440) {
      root.style.setProperty("--legend-width", `${saved}px`);
    }
  } catch {
    // Ignore storage errors
  }
  if (legendResizer) {
    let resizing = false;
    let startX = 0;
    let startW = 265;
    legendResizer.addEventListener("mousedown", (e) => {
      resizing = true;
      startX = e.clientX;
      const cur = parseFloat(getComputedStyle(root).getPropertyValue("--legend-width")) || 265;
      startW = cur;
      legendResizer.classList.add("dragging");
      e.preventDefault();
    });
    window.addEventListener("mousemove", (e) => {
      if (!resizing) return;
      const w = Math.max(200, Math.min(440, Math.round(startW + (e.clientX - startX))));
      root.style.setProperty("--legend-width", `${w}px`);
      callbacks.resizeAll();
    });
    window.addEventListener("mouseup", () => {
      if (!resizing) return;
      resizing = false;
      legendResizer.classList.remove("dragging");
      const cur = parseFloat(getComputedStyle(root).getPropertyValue("--legend-width")) || 265;
      try {
        localStorage.setItem(LEGEND_WIDTH_KEY, String(Math.round(cur)));
      } catch {
        // Ignore storage errors
      }
    });
  }

  // Events popover & Help modal
  byId("events-btn")?.addEventListener("click", () => {
    const pop = byId("events-popover");
    if (pop) pop.hidden = !pop.hidden;
  });
  byId("events-close")?.addEventListener("click", () => {
    const pop = byId("events-popover");
    if (pop) pop.hidden = true;
  });
  byId("help-btn")?.addEventListener("click", () => {
    const modal = byId("help-modal");
    if (modal) modal.hidden = false;
  });
  byId("help-close")?.addEventListener("click", () => {
    const modal = byId("help-modal");
    if (modal) modal.hidden = true;
  });
  byId("help-modal")?.addEventListener("click", (e) => {
    const modal = byId("help-modal");
    if (modal && e.target === modal) modal.hidden = true;
  });
}
