import type { Client, TimelineEvent } from "../client";
import { t } from "../i18n";
import type { PlaybackMetaDto, RecordingItemDto, RollingStatusDto } from "../protocol";
import { type RunEntry, showHistory } from "./previewHistory";
import { NS, type TimelineState } from "./state";
import { stopFollowing } from "./toolbar";

export interface SessionBannerOpts {
  variant: "warn" | "playback";
  badge: string;
  text: string;
  primaryLabel?: string;
  onPrimary?: () => void;
  secondaryLabel?: string;
  onSecondary?: () => void;
}

export interface RecordingUiDeps {
  readonly client: Client;
  readonly state: TimelineState;
  applyEvent(event: TimelineEvent): void;
  loadSeries(): Promise<void>;
  fitAllHistory(): void;
  resetStreamRenderEnd(): void;
  setMeasureText(text: string): void;
  openExportPopover(): void;
  showRecordingBanner(): void;
}

export interface RecordingUiController {
  wsRpcParam(): Record<string, string>;
  updateRollingUi(rolling: RollingStatusDto | null): void;
  syncSourceDropdown(): void;
  refreshRecordingsList(): Promise<void>;
  showSessionBanner(opts: SessionBannerOpts): void;
  hideSessionBanner(): void;
  saveRollingArchive(): Promise<void>;
  openRecordingSource(target: string): Promise<void>;
}

export function formatDurationClock(secs: number): string {
  const total = Math.max(0, Math.round(secs));
  const mm = String(Math.floor(total / 60)).padStart(2, "0");
  const ss = String(total % 60).padStart(2, "0");
  return `${mm}:${ss}`;
}

export function createRecordingUi(deps: RecordingUiDeps): RecordingUiController {
  const { client, state } = deps;
  let runs: RunEntry[] = [];
  const analysis = document.getElementById("preview-analysis");
  analysis?.addEventListener("click", async () => {
    const { showAnalysis } = await import("./analysis/Panel");
    showAnalysis(client, runs, runs[0]?.dir);
  });
  const toolsBtn = document.getElementById("preview-tools");
  toolsBtn?.addEventListener("click", async () => {
    const { showControlledTool } = await import("./tools/Panel");
    showControlledTool(client);
  });
  const bundleBtn = document.getElementById("preview-bundle");
  bundleBtn?.addEventListener("click", async () => {
    const { showBundleCompat } = await import("./bundle/Panel");
    showBundleCompat(client, runs, runs[0]?.dir);
  });

  function wsRpcParam(): Record<string, string> {
    return state.workspace ? { workspace: state.workspace } : {};
  }

  function updateRollingUi(rolling: RollingStatusDto | null): void {
    state.rollingStatus = rolling;
    const pill = document.getElementById("rolling-pill");
    const saveBtn = document.getElementById("save-rolling");
    if (pill) {
      if (rolling && (rolling.active || rolling.samples > 0)) {
        const cap = formatDurationClock(rolling.retentionSecs || 300);
        const cur = formatDurationClock(rolling.spanSecs || 0);
        pill.textContent = t("tl.rolling.pill", { cur, cap });
        pill.hidden = false;
      } else {
        pill.hidden = true;
      }
    }
    if (saveBtn) {
      saveBtn.hidden = !(rolling && rolling.samples > 0);
    }
  }

  function syncSourceDropdown(): void {
    const select = document.getElementById("recording-source") as HTMLSelectElement | null;
    if (analysis) analysis.hidden = client.channel !== "preview";
    if (bundleBtn) bundleBtn.hidden = client.channel !== "preview";
    if (toolsBtn) toolsBtn.hidden = client.channel !== "preview";
    if (!select) return;
    const liveGroup = document.createElement("optgroup");
    liveGroup.label = t("tl.source.groupLive");
    liveGroup.append(new Option(t("tl.source.live"), "live"));

    const children: HTMLElement[] = [liveGroup];
    if (client.channel === "preview") {
      for (const run of runs) {
        const date = run.modifiedUnixMs ? new Date(run.modifiedUnixMs).toLocaleString() : "";
        const option = new Option(`${date} · ${run.runId.slice(-8)}`, run.dir);
        option.title = run.dir;
        children.push(option);
      }
    } else if (state.recordingsList.length > 0) {
      const pbGroup = document.createElement("optgroup");
      pbGroup.label = t("tl.source.groupPlayback");
      for (const item of state.recordingsList) {
        const tag = item.status === "interrupted" ? t("tl.rec.interruptedTag") : "";
        const span = formatDurationClock(item.spanSecs);
        const baseLabel = item.kind === "rolling" ? t("tl.source.rolling") : item.label;
        const opt = new Option(`${baseLabel} (${span})${tag}`, item.id);
        opt.title = `${baseLabel} · ${span} · ${item.samples} pts`;
        pbGroup.append(opt);
      }
      children.push(pbGroup);
    }
    select.replaceChildren(...children);
    const activeVal = state.playbackMeta?.id ?? "live";
    if ([...select.options].some((o) => o.value === activeVal)) {
      select.value = activeVal;
    } else {
      select.value = "live";
    }
  }

  async function refreshRecordingsList(): Promise<void> {
    try {
      if (client.channel === "preview") {
        runs = (await client.call<{ runs: RunEntry[] }>("preview.run.list", wsRpcParam())).runs;
        syncSourceDropdown();
        return;
      }
      const reply = await client.call<{ recordings?: RecordingItemDto[] }>(
        "record.list",
        wsRpcParam(),
      );
      state.recordingsList = reply.recordings ?? [];
      syncSourceDropdown();
    } catch {
      // Ignore when backend is not connected yet
    }
  }

  function showSessionBanner(opts: SessionBannerOpts): void {
    const banner = document.getElementById("session-banner");
    const badge = document.getElementById("session-banner-badge");
    const text = document.getElementById("session-banner-text");
    const pri = document.getElementById("session-banner-primary") as HTMLButtonElement | null;
    const sec = document.getElementById("session-banner-secondary") as HTMLButtonElement | null;
    if (!banner || !badge || !text) return;
    banner.classList.remove("is-warn", "is-playback");
    banner.classList.add(opts.variant === "warn" ? "is-warn" : "is-playback");
    badge.textContent = opts.badge;
    text.textContent = opts.text;
    if (pri) {
      if (opts.primaryLabel && opts.onPrimary) {
        pri.textContent = opts.primaryLabel;
        pri.hidden = false;
        pri.onclick = opts.onPrimary;
      } else {
        pri.hidden = true;
        pri.onclick = null;
      }
    }
    if (sec) {
      if (opts.secondaryLabel && opts.onSecondary) {
        sec.textContent = opts.secondaryLabel;
        sec.hidden = false;
        sec.onclick = opts.onSecondary;
      } else {
        sec.hidden = true;
        sec.onclick = null;
      }
    }
    banner.hidden = false;
  }

  function hideSessionBanner(): void {
    const banner = document.getElementById("session-banner");
    if (banner) banner.hidden = true;
  }

  async function saveRollingArchive(): Promise<void> {
    try {
      const params: Record<string, unknown> = { ...wsRpcParam() };
      if (state.cursorA !== null && state.cursorB !== null) {
        params.t0 = Math.round(Math.min(state.cursorA, state.cursorB) * NS);
        params.t1 = Math.round(Math.max(state.cursorA, state.cursorB) * NS);
      }
      const res = await client.call<{ path: string; samples: number }>(
        "record.saveRolling",
        params,
      );
      state.lastRecording = {
        path: res.path,
        startedAt: null,
        endedAt: null,
        samples: res.samples,
        dropped: 0,
      };
      deps.setMeasureText(t("tl.rec.savedRollingMsg", { samples: res.samples, path: res.path }));
      deps.showRecordingBanner();
      await refreshRecordingsList();
    } catch (error) {
      deps.setMeasureText(String(error));
    }
  }

  async function openRecordingSource(target: string): Promise<void> {
    try {
      if (client.channel === "preview") {
        if (target !== "live") await showHistory(client, target, runs);
        syncSourceDropdown();
        return;
      }
      if (target === "live") {
        await client.call("record.close");
        state.playbackMeta = null;
        hideSessionBanner();
        state.streamBuffer.clear();
        state.lastRevision = 0;
        state.lastFollowQueryKey = "";
        state.clockPll.reset();
        const evReply = await client.call<{ events: TimelineEvent[] }>("events.query", {});
        state.halts = [];
        state.markers = [];
        state.allEvents = [];
        evReply.events.forEach((ev) => deps.applyEvent(ev));
        await deps.loadSeries();
        syncSourceDropdown();
        deps.setMeasureText(t("tl.rec.returnedLive"));
        return;
      }

      const opened = await client.call<{
        playback: PlaybackMetaDto;
        seriesCount: number;
        spanSecs: number;
      }>("record.open", {
        ...wsRpcParam(),
        target,
      });
      state.playbackMeta = opened.playback;
      stopFollowing(state);
      state.streamBuffer.clear();
      state.lastRevision = 0;
      state.lastFollowQueryKey = "";
      state.historyStart = 0;
      deps.resetStreamRenderEnd();

      const evReply = await client.call<{ events: TimelineEvent[] }>("events.query", {});
      state.halts = [];
      state.markers = [];
      state.allEvents = [];
      evReply.events.forEach((ev) => deps.applyEvent(ev));
      await deps.loadSeries();
      syncSourceDropdown();
      deps.fitAllHistory();

      const pb = opened.playback;
      const recoveredNote = pb.recovered
        ? t("tl.rec.recoveredTail", { bytes: pb.droppedTailBytes })
        : "";
      showSessionBanner({
        variant: "playback",
        badge: t("tl.sessionBanner.playback"),
        text: t("tl.rec.playbackBanner", {
          label: pb.label,
          samples: pb.samples,
          span: opened.spanSecs.toFixed(1),
          segs: pb.segments,
          recovered: recoveredNote,
        }),
        primaryLabel: t("tl.rec.backToLive"),
        onPrimary: () => {
          void openRecordingSource("live");
        },
        secondaryLabel: t("tl.recBanner.csv"),
        onSecondary: () => {
          deps.openExportPopover();
        },
      });
      deps.setMeasureText(t("tl.rec.loadedPlayback", { label: pb.label, samples: pb.samples }));
    } catch (error) {
      deps.setMeasureText(String(error));
      syncSourceDropdown();
    }
  }

  return {
    wsRpcParam,
    updateRollingUi,
    syncSourceDropdown,
    refreshRecordingsList,
    showSessionBanner,
    hideSessionBanner,
    saveRollingArchive,
    openRecordingSource,
  };
}
