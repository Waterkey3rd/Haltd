/**
 * Browser lifecycle wiring for `TimelineStore`: WS connection hooks, theme &
 * locale change listeners, VS Code `postMessage` bridge, keyboard shortcuts,
 * visibility wakeup, and background polling timers.
 */

import { notifyHostBridgeReady } from "../core/hostBridge";
import { onLocaleChange } from "../i18n";
import { wireKeyboardShortcuts } from "./shortcuts";
import { pollRttSignals } from "./statusSync";
import type { TimelineStore } from "./store";

const STATUS_MS = 1000;

export function startTimelineLifecycle(store: TimelineStore): () => void {
  const cleanups: Array<() => void> = [];

  if (!store.minimalNonTimeline) {
    store.statusSync.wireClientEvents();
    const prevOnConn = store.client.onConnection;
    store.client.onConnection = (connected) => {
      prevOnConn(connected);
      store.plugins.resetPollRevisions();
      if (connected) void store.plugins.pollPluginUiPanels();
    };
  }

  store.themeManager.onChange(() => {
    store.applyEffectiveCanvasTheme();
    store.bumpUi();
  });

  cleanups.push(
    onLocaleChange(() => {
      store.localeTick.value = store.localeTick.peek() + 1;
      store.bumpUi();
      store.notifyDocks("theme");
      store.queryCtrl.scheduler.invalidate("inspector");
      if (!store.minimalNonTimeline) void store.statusSync.refreshStatus();
    }),
  );

  const onMessage = (event: MessageEvent) => {
    const msg = event.data as { type?: string; target?: string; workspace?: string } | null;
    if (!msg || typeof msg !== "object") return;
    if (msg.type === "haltd:open-recording" && typeof msg.target === "string") {
      if (msg.workspace) store.state.workspace = msg.workspace;
      void store.recordingUi.openRecordingSource(msg.target);
    } else if (msg.type === "haltd:reload-series") {
      if (typeof msg.workspace === "string") store.syncWorkspaceParam(msg.workspace);
      void store.queryCtrl.loadSeries();
      void store.presetController.refreshFromServer(true);
    } else if (msg.type === "haltd:set-workspace" && typeof msg.workspace === "string") {
      if (store.syncWorkspaceParam(msg.workspace)) {
        void store.presetController.refreshFromServer();
        void store.recordingUi.refreshRecordingsList();
      }
    }
  };
  window.addEventListener("message", onMessage);
  cleanups.push(() => window.removeEventListener("message", onMessage));

  cleanups.push(
    wireKeyboardShortcuts({
      state: store.state,
      scheduler: store.queryCtrl.scheduler,
      requestRefresh: () => store.queryCtrl.requestRefresh(),
      toggleFollow: () => store.toggleFollow(),
      fitAllHistory: () => store.seriesActions.fitAllHistory(),
      clearCursors: () => store.seriesActions.clearCursors(),
      removeSignal: (item) => store.seriesActions.removeSignal(item),
      toggleSignalHide: (item) => store.seriesActions.toggleSignalHide(item),
      toggleSignalSolo: (item) => store.seriesActions.toggleSignalSolo(item),
      autoScaleTrackY: (name) => store.seriesActions.autoScaleTrackY(name),
      focusExprInput: () => store.focusExprInput(),
      openCommandPalette: () => store.openCommandPalette(),
      toggleHelp: () => {
        store.helpOpen.value = !store.helpOpen.peek();
      },
      closeTopOverlays: () => store.closeTopOverlays(),
      onUiChange: () => store.bumpUi(),
    }),
  );

  const onVisibility = () => {
    if (!document.hidden) store.queryCtrl.scheduler.wake();
  };
  document.addEventListener("visibilitychange", onVisibility);
  cleanups.push(() => document.removeEventListener("visibilitychange", onVisibility));

  store.client.connect();
  notifyHostBridgeReady();

  if (!store.minimalNonTimeline) {
    const t1 = window.setInterval(() => void store.statusSync.refreshStatus(), STATUS_MS);
    const t2 = window.setInterval(() => {
      if (store.state.recording) store.recordTick.value = store.recordTick.peek() + 1;
    }, 500);
    const t3 = window.setInterval(() => {
      pollRttSignals(store.client, store.state, () => store.bumpUi());
      void store.plugins.pollLiveDerivedOverlays();
    }, STATUS_MS);
    const t4 = window.setInterval(() => void store.plugins.pollPluginUiPanels(), 5000);
    cleanups.push(() => {
      window.clearInterval(t1);
      window.clearInterval(t2);
      window.clearInterval(t3);
      window.clearInterval(t4);
    });
  }

  return () => {
    store.plugins.dispose();
    for (const fn of cleanups) fn();
  };
}
