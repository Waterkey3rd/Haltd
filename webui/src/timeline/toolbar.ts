import type { Client, TimelineEvent } from "../client";
import { getLocale, t } from "../i18n";
import type { ThemeManager, ThemePreference } from "../theme";
import { requestControl } from "./brokerControl";
import { eventKindInfo } from "./cursors";
import { byId, el } from "./dom";
import type { DrawerController } from "./drawerController";
import { defaultExportFilename, saveExportViaHostOrBrowser } from "./exportCsv";
import { KEYBOARD_HELP, MOUSE_HELP, type ShortcutHelpItem } from "./keymap";
import { FOLLOW_LAG_S, formatSeconds, spanSeconds } from "./math";
import { addSignalExpr, draftSignals, editDraft, statusMessage, toggleRecord } from "./planDraft";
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
  drawer: DrawerController;
  onOpenExport?: () => void;
  onRateChanged?: () => void;
  onSelectSource?: (target: string) => void;
  onRecordingStopped?: (info: {
    path: string;
    startedNs?: number;
    samples: number;
    dropped?: number;
  }) => void;
}

const RATE_PRESETS_HZ = [
  100_000, 50_000, 20_000, 10_000, 6_250, 5_000, 2_500, 2_000, 1_000, 500, 200, 100, 50, 20, 10,
] as const;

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
  if (state.followLive) state.viewEnd = nowSeconds(state) - FOLLOW_LAG_S;
  state.followLive = false;
  state.clockPll.reset();
  syncFollowButton(state);
}

export function formatRateHz(hz: number): string {
  if (hz <= 0) return t("tl.sample.off");
  if (hz >= 1000) {
    const khz = hz / 1000;
    return `${Number.isInteger(khz) ? khz : Number(khz.toFixed(2))} kHz`;
  }
  return `${hz} Hz`;
}

export function buildRateOptions(
  maxHz: number,
  currentHz: number,
): Array<{ value: number; label: string }> {
  const cap = Math.max(1, Math.floor(maxHz || 1000));
  const values = new Set<number>(RATE_PRESETS_HZ.filter((hz) => hz <= cap));
  values.add(cap);
  if (currentHz > 0) values.add(currentHz);
  return [
    { value: 0, label: t("tl.sample.off") },
    ...[...values].sort((a, b) => b - a).map((value) => ({ value, label: formatRateHz(value) })),
  ];
}

export function showRate(rate: RateReply, state?: TimelineState): void {
  if (state) state.sampleRateHz = rate.rateHz;
  const select = byId<HTMLSelectElement>("rate");
  if (!select) return;
  const options = buildRateOptions(rate.maxHz, rate.rateHz);
  const sig = `${getLocale()}|${options.map((o) => o.value).join(",")}`;
  if (select.dataset.rateSig !== sig) {
    select.replaceChildren(...options.map((o) => new Option(o.label, String(o.value))));
    select.dataset.rateSig = sig;
  }
  select.value = String(rate.rateHz);
  select.title = t("tl.sample.titleMax", { max: formatRateHz(rate.maxHz) });
  select.classList.toggle("off", rate.rateHz === 0);
}

export function formatRecordLabel(elapsedSec: number): string {
  const total = Math.max(0, Math.floor(elapsedSec));
  return `${String(Math.floor(total / 60)).padStart(2, "0")}:${String(total % 60).padStart(2, "0")}`;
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
    button.replaceChildren(
      el("span", { cls: "rec-dot-pulse" }),
      el("span", { cls: "rec-btn-text", text: timeText }),
    );
    button.classList.add("active");
  } else {
    const lbl = button.querySelector(".rec-btn-text");
    if (lbl && lbl.textContent !== timeText) lbl.textContent = timeText;
  }
}

export function setConnectionStatus(
  text: string,
  status: "connected" | "disconnected" | "reconnecting",
): void {
  const conn = byId("connection");
  if (!conn) return;
  const cls =
    status === "connected" ? "connected" : status === "disconnected" ? "disconnected" : "";
  conn.replaceChildren(el("span", { cls: `status-dot ${cls}` }), document.createTextNode(text));
}

export function updateSuggestions(state: TimelineState): void {
  const exprList = byId<HTMLDataListElement>("expr-suggestions");
  if (exprList) {
    const items =
      byId<HTMLSelectElement>("mode")?.value === "rtt"
        ? state.rttSignals.map((s) => s.name)
        : state.exprHistory;
    exprList.replaceChildren(...items.map((v) => new Option(v, v)));
  }
  const groupList = byId<HTMLDataListElement>("group-suggestions");
  if (groupList) {
    const groups = [...new Set(state.series.map((s) => s.group).filter(Boolean) as string[])];
    groupList.replaceChildren(...groups.map((g) => new Option(g, g)));
  }
}

const NOTABLE_EVENT_KINDS = new Set([1, 3, 4, 6, 7]);

export function updateEventsUi(
  state: TimelineState,
  onJumpToEvent: (ev: TimelineEvent) => void,
): void {
  const notable = state.allEvents.filter((e) => NOTABLE_EVENT_KINDS.has(e.kind));
  const btn = byId<HTMLButtonElement>("events-btn");
  if (btn) btn.textContent = t("tl.events.btn", { count: notable.length });
  const list = byId("events-list");
  if (!list) return;
  if (notable.length === 0) {
    list.replaceChildren(el("div", { cls: "drawer-empty", text: t("tl.events.empty") }));
    return;
  }
  list.replaceChildren(
    ...notable
      .slice(-60)
      .reverse()
      .map((ev) => {
        const info = eventKindInfo(state, ev.kind);
        return el(
          "div",
          { cls: "event-row", title: t("tl.events.jumpTitle"), onclick: () => onJumpToEvent(ev) },
          el("span", { cls: `event-tag ${info.cls}`, text: info.label }),
          el("span", { text: `t = ${ev.t.toFixed(4)} s` }),
        );
      }),
  );
}

export function exportPngSnapshot(state: TimelineState): void {
  const measureEl = byId("measure");
  const active = state.tracks.filter((g) => !(state.groupYScales.get(g.name)?.collapsed ?? false));
  if (active.length === 0) {
    if (measureEl) measureEl.textContent = t("tl.snapshot.empty");
    return;
  }
  const dpr = devicePixelRatio || 1;
  const pad = Math.round(16 * dpr);
  const headerH = Math.round(36 * dpr);
  const titleH = Math.round(22 * dpr);
  const gap = Math.round(8 * dpr);
  const width = Math.max(...active.map((g) => g.plot.ctx.canvas.width)) + pad * 2;
  const height =
    headerH + active.reduce((s, g) => s + g.plot.ctx.canvas.height + titleH + gap, 0) + pad * 2;

  const out = Object.assign(document.createElement("canvas"), { width, height });
  const ctx = out.getContext("2d");
  if (!ctx) return;

  ctx.fillStyle = state.canvasTheme.bg;
  ctx.fillRect(0, 0, width, height);
  ctx.fillStyle = state.canvasTheme.axisStroke;
  ctx.font = `bold ${Math.round(13 * dpr)}px system-ui, sans-serif`;
  ctx.fillText(
    `Haltd Timeline — ${byId("connection")?.textContent ?? "Haltd Timeline"}   ${measureEl?.textContent ?? ""}`,
    pad,
    pad + Math.round(16 * dpr),
  );

  let y = pad + headerH;
  for (const g of active) {
    ctx.fillStyle = state.canvasTheme.axisStroke;
    ctx.font = `600 ${Math.round(11 * dpr)}px ui-monospace, monospace`;
    ctx.fillText(
      `${g.name}: ${g.members.map((m) => m.name).join(", ")}`,
      pad,
      y + Math.round(14 * dpr),
    );
    y += titleH;
    ctx.drawImage(g.plot.ctx.canvas, pad, y);
    ctx.drawImage(g.overlayCanvas, pad, y);
    y += g.plot.ctx.canvas.height + gap;
  }

  const filename = defaultExportFilename(state.activePresetName, "png");
  if (measureEl) measureEl.textContent = t("tl.snapshot.saving", { filename });
  void saveExportViaHostOrBrowser({
    kind: "png",
    defaultFilename: filename,
    dataUrl: out.toDataURL("image/png"),
  }).then((res) => {
    if (!measureEl) return;
    measureEl.textContent = res.cancelled
      ? t("tl.snapshot.cancelled")
      : res.ok
        ? (res.message ?? t("tl.snapshot.saved", { filename }))
        : t("tl.snapshot.failed", { error: res.message ?? t("tl.export.unknownError") });
  });
}

function fillHelpGrid(id: string, items: readonly ShortcutHelpItem[]): void {
  byId(id)?.replaceChildren(
    ...items.flatMap((item) => [
      el("div", undefined, el("kbd", { text: item.keysKey ? t(item.keysKey) : item.keys })),
      el("div", { text: t(item.descriptionKey) }),
    ]),
  );
}

export function renderHelpModal(): void {
  fillHelpGrid("help-keyboard-grid", KEYBOARD_HELP);
  fillHelpGrid("help-mouse-grid", MOUSE_HELP);
}

function wireLegendResizer(resizeAll: () => void): void {
  const resizer = byId("legend-resizer");
  const root = document.documentElement;
  try {
    const saved = Number(localStorage.getItem(LEGEND_WIDTH_KEY));
    if (saved >= 200 && saved <= 440) root.style.setProperty("--legend-width", `${saved}px`);
  } catch {
    // Ignore storage errors
  }
  if (!resizer) return;
  let resizing = false;
  let startX = 0;
  let startW = 265;
  resizer.addEventListener("mousedown", (e) => {
    resizing = true;
    startX = e.clientX;
    startW = parseFloat(getComputedStyle(root).getPropertyValue("--legend-width")) || 265;
    resizer.classList.add("dragging");
    e.preventDefault();
  });
  window.addEventListener("mousemove", (e) => {
    if (!resizing) return;
    const w = Math.max(200, Math.min(440, Math.round(startW + (e.clientX - startX))));
    root.style.setProperty("--legend-width", `${w}px`);
    resizeAll();
  });
  window.addEventListener("mouseup", () => {
    if (!resizing) return;
    resizing = false;
    resizer.classList.remove("dragging");
    const cur = parseFloat(getComputedStyle(root).getPropertyValue("--legend-width")) || 265;
    try {
      localStorage.setItem(LEGEND_WIDTH_KEY, String(Math.round(cur)));
    } catch {
      // Ignore storage errors
    }
  });
}

export function wireToolbar(
  client: Client,
  state: TimelineState,
  themeManager: ThemeManager,
  callbacks: ToolbarCallbacks,
): void {
  renderHelpModal();

  const themeSelect = byId<HTMLSelectElement>("theme-select");
  if (themeSelect) {
    themeSelect.value = themeManager.getPreference();
    themeSelect.addEventListener("change", () =>
      themeManager.setPreference(themeSelect.value as ThemePreference),
    );
  }

  let acTimer: number | undefined;
  const exprInput = byId<HTMLInputElement>("expr");
  const modeSelect = byId<HTMLSelectElement>("mode");
  modeSelect?.addEventListener("change", () => updateSuggestions(state));
  exprInput?.addEventListener("input", () => {
    if (acTimer !== undefined) window.clearTimeout(acTimer);
    const query = exprInput.value.trim();
    if ((modeSelect?.value ?? "auto") === "rtt" || query.length < 2) {
      updateSuggestions(state);
      return;
    }
    acTimer = window.setTimeout(() => {
      void client
        .call<{ items: Array<{ name: string; type: string }> }>("symbols.complete", {
          query,
          limit: 40,
        })
        .then((reply) => {
          const list = byId<HTMLDataListElement>("expr-suggestions");
          if (!list || (modeSelect?.value ?? "auto") === "rtt") return;
          const seen = new Set<string>();
          const opts: HTMLOptionElement[] = [];
          for (const item of reply.items ?? []) {
            if (!seen.has(item.name)) {
              seen.add(item.name);
              opts.push(new Option(`${item.name} — ${item.type}`, item.name));
            }
          }
          const q = query.toLowerCase();
          for (const hist of state.exprHistory) {
            if (!seen.has(hist) && hist.toLowerCase().includes(q)) {
              seen.add(hist);
              opts.push(new Option(hist, hist));
            }
          }
          list.replaceChildren(...opts);
        })
        .catch(() => updateSuggestions(state));
    }, 120);
  });

  byId<HTMLFormElement>("add")?.addEventListener("submit", async (event) => {
    event.preventDefault();
    const expr = exprInput?.value.trim() ?? "";
    if (!expr || !exprInput) return;
    const mode = modeSelect?.value ?? "auto";
    const group = byId<HTMLInputElement>("group")?.value.trim() || null;
    try {
      if (mode === "rtt") {
        await client.call("rtt.plot", { rttSignal: expr, group });
      } else {
        await addSignalExpr(client, state, expr, mode, group);
        state.exprHistory = [expr, ...state.exprHistory.filter((x) => x !== expr)].slice(0, 24);
        saveExprHistory(state.exprHistory);
        updateSuggestions(state);
      }
      exprInput.value = "";
      await callbacks.loadSeries();
    } catch (error) {
      statusMessage(String(error));
    }
  });

  byId<HTMLSelectElement>("rate")?.addEventListener("change", async (event) => {
    const sel = event.target as HTMLSelectElement;
    try {
      await editDraft(client, state, draftSignals(state), Number(sel.value));
      const rate = await client.call<RateReply>("timeline.rate");
      showRate(state.lastConnectedTarget ? rate : { ...rate, rateHz: state.sampleRateHz }, state);
      await callbacks.loadSeries();
      callbacks.onRateChanged?.();
    } catch (error) {
      statusMessage(String(error));
      sel.value = String(state.sampleRateHz);
    }
  });

  byId<HTMLSelectElement>("division")?.addEventListener("change", (event) => {
    state.division = Number((event.target as HTMLSelectElement).value);
    syncDivisionControls(state);
    void callbacks.refresh();
  });

  byId("follow")?.addEventListener("click", () => {
    state.followLive = !state.followLive;
    state.clockPll.reset();
    if (state.followLive) state.viewEnd = nowSeconds(state) - FOLLOW_LAG_S;
    syncFollowButton(state);
    void callbacks.refresh();
  });
  byId("fit-btn")?.addEventListener("click", () => callbacks.fitAllHistory());

  for (const intent of ["halt", "go", "reset"] as const) {
    byId(`target-${intent}`)?.addEventListener("click", async () => {
      if (state.pendingControl || state.requestingControl) return;
      if (intent === "reset" && !window.confirm(t("tl.reset.confirm"))) return;
      state.requestingControl = true;
      try {
        state.pendingControl = await requestControl(client, intent);
        if (state.pendingControl) {
          statusMessage(t("tl.preview.pending", { id: state.pendingControl.approvalId }));
        }
      } catch (error) {
        statusMessage(String(error));
      } finally {
        state.requestingControl = false;
      }
    });
  }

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
  byId("record")?.addEventListener(
    "click",
    () =>
      void toggleRecord(client, state, {
        syncRecordButton: (active) => syncRecordButton(state, active),
        syncFollowButton: () => syncFollowButton(state),
        stopFollowing: () => stopFollowing(state),
        loadSeries: callbacks.loadSeries,
        onRecordingStopped: callbacks.onRecordingStopped,
      }),
  );
  byId<HTMLSelectElement>("recording-source")?.addEventListener("change", (event) => {
    callbacks.onSelectSource?.((event.target as HTMLSelectElement).value || "live");
  });
  byId("snapshot")?.addEventListener("click", () => exportPngSnapshot(state));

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
    try {
      await editDraft(client, state, [], state.sampleRateHz, true);
    } catch (error) {
      return statusMessage(String(error));
    }
    await callbacks.loadSeries();
  });

  for (const tab of ["rtt", "cursors", "derived", "fft"] as const) {
    byId(`tab-${tab}`)?.addEventListener("click", () => callbacks.drawer.toggleNative(tab));
  }
  byId("drawer-close")?.addEventListener("click", () => callbacks.drawer.close());

  wireLegendResizer(callbacks.resizeAll);

  byId("events-btn")?.addEventListener("click", () => {
    const pop = byId("events-popover");
    if (pop) pop.hidden = !pop.hidden;
  });
  byId("events-close")?.addEventListener("click", () => {
    const pop = byId("events-popover");
    if (pop) pop.hidden = true;
  });
  const helpModal = byId("help-modal");
  byId("help-btn")?.addEventListener("click", () => {
    if (helpModal) helpModal.hidden = false;
  });
  byId("help-close")?.addEventListener("click", () => {
    if (helpModal) helpModal.hidden = true;
  });
  helpModal?.addEventListener("click", (e) => {
    if (e.target === helpModal) helpModal.hidden = true;
  });
}
