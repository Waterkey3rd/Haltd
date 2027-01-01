/**
 * Built-in Live Watch UI extension registered onto the unified `UiExtensionRegistry`.
 */

import "../../views/liveWatch/liveWatch.css";
import { useEffect, useMemo, useRef } from "preact/hooks";
import { t } from "../../i18n";
import { LiveWatchApp } from "../../views/liveWatch/LiveWatchApp";
import { WatchStore } from "../../views/liveWatch/watchStore";
import type { TimelineStore } from "../store";

interface WatchController {
  store: WatchStore | null;
  active: boolean;
  pending: string[];
}

function LiveWatchSurface({
  timeline,
  active,
  ctrl,
}: {
  timeline: TimelineStore;
  active: boolean;
  ctrl: WatchController;
}) {
  const activeRef = useRef(active);
  activeRef.current = active;
  ctrl.active = active;

  const watchStore = useMemo(() => {
    const ws = new WatchStore(
      timeline.client,
      () => !document.hidden && activeRef.current,
      () => timeline.state.workspace,
      () => void timeline.queryCtrl.loadSeries(),
    );
    ctrl.store = ws;
    return ws;
  }, [timeline, ctrl]);

  useEffect(() => {
    for (const expr of ctrl.pending.splice(0)) watchStore.add(expr, true);
    return () => {
      watchStore.dispose();
      if (ctrl.store === watchStore) ctrl.store = null;
    };
  }, [watchStore, ctrl]);

  return <LiveWatchApp store={watchStore} />;
}

export function registerLiveWatch(store: TimelineStore): () => void {
  const ctrl: WatchController = { store: null, active: false, pending: [] };
  const disposeAction = store.registerSurfaceAction("watch", (expr) => {
    if (ctrl.store) ctrl.store.add(expr, true);
    else ctrl.pending.push(expr);
    if (!ctrl.active) store.selectSurface("watch");
  });
  const disposeExt = store.registry.registerExtension({
    id: "haltd.builtin.watch",
    surfaces: [
      {
        id: "watch",
        order: 20,
        title: () => t("nav.watch"),
        path: "/watch",
        canSplit: true,
        splitLabel: () => t("wb.split.watch"),
        paneClass: "wb-watch-pane",
        keywords: "watch live variables 监视 变量",
        render: ({ active }) => <LiveWatchSurface timeline={store} active={active} ctrl={ctrl} />,
      },
    ],
  });
  return () => {
    disposeAction();
    disposeExt();
  };
}
