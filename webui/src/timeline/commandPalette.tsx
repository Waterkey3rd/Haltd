/**
 * Declarative Preact + Signals `Ctrl+K` / `Cmd+K` Command Palette.
 */

import { useEffect, useMemo, useRef, useState } from "preact/hooks";
import { t } from "../i18n";
import { KIT_ICONS, KitIcon, useClickOutside } from "../kit/ui";
import type { TimelineStore } from "./store";

export interface PaletteItem {
  id: string;
  group: string;
  label: string;
  detail?: string;
  shortcut?: string;
  keywords?: string;
  run: () => void | Promise<void>;
}

type TKey = Parameters<typeof t>[0];

export function matchPaletteScore(
  item: Pick<PaletteItem, "label" | "detail" | "keywords">,
  query: string,
): number {
  const q = query.trim().toLowerCase();
  if (!q) return 1;
  const hay = `${item.label} ${item.detail ?? ""} ${item.keywords ?? ""}`.toLowerCase();
  let score = 0;
  for (const tok of q.split(/\s+/).filter(Boolean)) {
    const idx = hay.indexOf(tok);
    if (idx < 0) return 0;
    score += idx === 0 ? 10 : hay[idx - 1] === " " ? 6 : 2;
  }
  return score;
}

export function filterPaletteItems(items: readonly PaletteItem[], query: string): PaletteItem[] {
  const q = query.trim();
  if (!q) return [...items];
  return items
    .map((item) => ({ item, score: matchPaletteScore(item, q) }))
    .filter((x) => x.score > 0)
    .sort((a, b) => b.score - a.score)
    .map((x) => x.item);
}

function buildPaletteItems(
  store: TimelineStore,
  rawQuery: string,
  remoteSymbols: readonly { name: string; type: string }[],
): PaletteItem[] {
  const { state } = store;
  const q = rawQuery.trim();
  const [gSig, gRun, gAct, gView] = [
    t("tl.cmd.groupSignals"),
    t("tl.cmd.groupRuns"),
    t("tl.cmd.groupActions"),
    t("tl.cmd.groupViews"),
  ];
  const items: PaletteItem[] = [];
  const push = (
    id: string,
    group: string,
    label: string,
    run: () => void | Promise<void>,
    extra?: Pick<PaletteItem, "detail" | "shortcut" | "keywords">,
  ) => items.push({ id, group, label, run, ...extra });

  if (q && !q.startsWith(">")) {
    push(
      `add-raw:${q}`,
      gSig,
      t("tl.cmd.addExpr", { expr: q }),
      () => store.addExpression(q, "auto", null),
      {
        shortcut: "Enter",
        keywords: q,
      },
    );
  }
  for (const sym of remoteSymbols) {
    push(`sym:${sym.name}`, gSig, sym.name, () => store.addExpression(sym.name, "auto", null), {
      detail: sym.type,
      keywords: `${sym.name} ${sym.type} symbol elf`,
    });
  }
  for (const sig of state.rttSignals.slice(0, 12)) {
    push(`rtt:${sig.name}`, gSig, sig.name, () => store.addExpression(sig.name, "rtt", null), {
      detail: "RTT",
      keywords: `rtt signal ${sig.name}`,
    });
  }
  if (!q) {
    for (const expr of state.exprHistory.slice(0, 4)) {
      push(`hist:${expr}`, gSig, expr, () => store.addExpression(expr, "auto", null), {
        detail: "Recent",
        keywords: expr,
      });
    }
  }
  if (state.offlineView) {
    push("run:live", gRun, t("tl.cmd.returnLive"), () => store.openRecordingSource("live"), {
      keywords: "live target back return 实时 返回",
    });
  }
  for (const run of store.runs.peek().slice(0, 8)) {
    const date = run.modifiedUnixMs ? new Date(run.modifiedUnixMs).toLocaleString() : "";
    push(
      `run:${run.dir}`,
      gRun,
      `${run.runId.slice(-8)} · ${date}`,
      () => store.openRecordingSource(run.dir),
      {
        detail: run.runId,
        keywords: `replay history run hlrec 回放 历史 ${run.runId}`,
      },
    );
  }

  const actions: ReadonlyArray<[string, TKey, string, () => void, TKey?, string?]> = [
    [
      "act:follow",
      "tl.follow.title",
      "follow pause live 跟随 暂停",
      () => store.toggleFollow(),
      undefined,
      "Space",
    ],
    ["act:record", "tl.record.title", "record hlrec 录制", () => void store.toggleRecording()],
    [
      "act:fit",
      "tl.fit.title",
      "fit zoom all history 缩放 适配",
      () => store.seriesActions.fitAllHistory(),
      undefined,
      "Ctrl+0",
    ],
    [
      "act:fft",
      "tl.axis.fft",
      "fft spectrum frequency thd 频谱",
      () => store.openDrawer("fft"),
      "tl.axis.fftTitle",
    ],
    [
      "act:analysis",
      "tl.preview.analysis",
      "offline analysis operator diff decode 离线分析 算子",
      () => store.openAnalysis(),
    ],
    [
      "act:plugins",
      "tl.plugins.label",
      "plugins uart fft parser source 插件",
      () => store.openPluginsModal(),
      "tl.plugins.title",
    ],
    [
      "act:presets",
      "tl.presets.heading",
      "presets layout save load 预设",
      () => store.openPopover("presets"),
    ],
    ["act:export", "tl.export.label", "export csv 导出", () => store.openPopover("export")],
    ["act:png", "tl.snapshot.title", "png snapshot screenshot 截图", () => store.exportPng()],
    [
      "act:layout",
      "tl.layout.title",
      "grouped split lanes 分轨 合轨",
      () => store.toggleSplitLanes(),
    ],
    ["act:bands", "tl.bands.title", "bands envelope min max 包络", () => store.toggleShowBands()],
    ["act:bundle", "tl.preview.bundle", "bundle compat 离线包 兼容", () => store.openBundle()],
    ["act:tools", "tl.preview.tools", "controlled tool sweep 受控工具", () => store.openTools()],
    [
      "act:lang",
      "nav.langToggle",
      "language english chinese 语言 中文",
      () => store.toggleLanguage(),
    ],
    [
      "act:help",
      "tl.help.heading",
      "help shortcuts keyboard 快捷键 帮助",
      () => {
        store.helpOpen.value = !store.helpOpen.peek();
      },
      undefined,
      "?",
    ],
  ];
  for (const [id, lbl, keywords, run, det, shortcut] of actions) {
    push(id, gAct, t(lbl), run, { detail: det ? t(det) : undefined, shortcut, keywords });
  }
  for (const cmd of store.registry.getCommands()) {
    push(`ext:${cmd.id}`, cmd.group(), cmd.label(), cmd.run, {
      detail: cmd.detail?.(),
      shortcut: cmd.shortcut,
      keywords: cmd.keywords,
    });
  }
  for (const panel of store.pluginPanels.peek()) {
    push(
      `plugin-ui:${panel.id}`,
      t("tl.plugins.label"),
      panel.title,
      () => {
        if (panel.slot === "drawer") store.openDrawer(`plugin:${panel.id}`);
        else if (panel.slot === "panel") store.selectPluginSurface(`plugin:${panel.id}`);
        else store.pluginDialog.value = panel;
      },
      { detail: panel.id, keywords: `plugin ui ${panel.title} ${panel.id}` },
    );
  }
  for (const [surf, lbl, keywords] of [
    ["timeline", "nav.timeline", "timeline waveform oscilloscope 波形 时间轴"],
    ["console", "nav.rtt", "rtt uart console logs 串口 日志"],
    ["info", "nav.info", "info memory map pack matrix 工程 内存"],
  ] as const) {
    push(`view:${surf}`, gView, t(lbl), () => store.selectSurface(surf), { keywords });
  }
  const extSurfaces = store.registry.getSurfaces();
  for (const extSurf of extSurfaces) {
    push(`view:ext:${extSurf.id}`, gView, extSurf.title(), () => store.openAnySurface(extSurf.id), {
      keywords: `panel plugin surface ${extSurf.title()} ${extSurf.keywords ?? ""}`,
    });
  }
  push("view:split-console", gView, t("wb.split.console"), () => store.setSplit("console"), {
    keywords: "split pane console rtt uart 分屏 串口",
  });
  for (const extSurf of extSurfaces.filter((s) => s.canSplit)) {
    push(
      `view:split-${extSurf.id}`,
      gView,
      extSurf.splitLabel?.() ?? extSurf.title(),
      () => store.setSplit(extSurf.id),
      { keywords: `split pane ${extSurf.title()} ${extSurf.keywords ?? ""} 分屏` },
    );
  }
  push("view:split-off", gView, t("wb.split.off"), () => store.setSplit(null), {
    keywords: "single pane unsplit 单屏",
  });
  return items;
}

export function CommandPaletteModal({ store }: { store: TimelineStore }) {
  const { open, initialQuery, seq } = store.cmdPalette.value;
  void store.localeTick.value;
  void store.registry.version.value;
  const [query, setQuery] = useState("");
  const [activeIdx, setActiveIdx] = useState(0);
  const [remoteSymbols, setRemoteSymbols] = useState<{ name: string; type: string }[]>([]);
  const inputRef = useRef<HTMLInputElement>(null);
  const cardRef = useRef<HTMLDivElement>(null);
  const refs = useMemo(() => [cardRef], []);
  useClickOutside(open, refs, store.closeCommandPalette);

  useEffect(() => {
    if (!open) return setRemoteSymbols([]);
    setQuery(initialQuery);
    setActiveIdx(0);
    setRemoteSymbols([]);
    window.requestAnimationFrame(() => {
      inputRef.current?.focus();
      inputRef.current?.select();
    });
  }, [open, initialQuery, seq]);

  useEffect(() => {
    const q = query.trim();
    if (!open || q.length < 2 || q.startsWith(">")) return setRemoteSymbols([]);
    let cancelled = false;
    const timer = window.setTimeout(() => {
      void store.client
        .call<{ items?: { name: string; type: string }[] }>("symbols.complete", {
          query: q,
          limit: 12,
        })
        .then((res) => !cancelled && setRemoteSymbols(res.items ?? []))
        .catch(() => undefined);
    }, 100);
    return () => {
      cancelled = true;
      window.clearTimeout(timer);
    };
  }, [store.client, open, query]);

  const visibleItems = useMemo(() => {
    if (!open) return [];
    const filterQ = query.startsWith(">") ? query.slice(1) : query;
    return filterPaletteItems(buildPaletteItems(store, query, remoteSymbols), filterQ).slice(0, 32);
  }, [store, open, query, remoteSymbols]);

  if (!open) return null;
  const clampedIdx = visibleItems.length ? Math.min(activeIdx, visibleItems.length - 1) : 0;
  const execute = (idx: number) => {
    const item = visibleItems[idx];
    if (!item) return;
    store.closeCommandPalette();
    void Promise.resolve(item.run()).catch(() => undefined);
  };

  let lastGroup = "";
  return (
    <div id="cmd-palette" class="modal-backdrop cmd-palette-backdrop">
      <div
        ref={cardRef}
        class="ui-col cmd-palette-card"
        role="dialog"
        aria-modal="true"
        aria-label={t("tl.cmd.title")}
      >
        <div class="ui-row cmd-palette-input-row">
          <KitIcon path={KIT_ICONS.search} size={14} class="icon" />
          <input
            ref={inputRef}
            id="cmd-palette-input"
            type="text"
            placeholder={t("tl.cmd.placeholder")}
            autocomplete="off"
            spellcheck={false}
            value={query}
            onInput={(e) => {
              setQuery((e.target as HTMLInputElement).value);
              setActiveIdx(0);
            }}
            onKeyDown={(e) => {
              if (e.key === "ArrowDown" && visibleItems.length) {
                e.preventDefault();
                setActiveIdx((i) => (i + 1) % visibleItems.length);
              } else if (e.key === "ArrowUp" && visibleItems.length) {
                e.preventDefault();
                setActiveIdx((i) => (i - 1 + visibleItems.length) % visibleItems.length);
              } else if (e.key === "Enter") {
                e.preventDefault();
                execute(clampedIdx);
              } else if (e.key === "Escape") {
                e.preventDefault();
                store.closeCommandPalette();
              }
            }}
          />
          <kbd>Esc</kbd>
        </div>

        <div id="cmd-palette-list" class="cmd-palette-list" role="listbox">
          {visibleItems.length === 0 ? (
            <div class="cmd-palette-empty">{t("tl.cmd.empty")}</div>
          ) : (
            visibleItems.map((item, idx) => {
              const showGroup = item.group !== lastGroup;
              lastGroup = item.group;
              return (
                <div key={item.id}>
                  {showGroup && <div class="cmd-palette-group">{item.group}</div>}
                  <button
                    type="button"
                    role="option"
                    aria-selected={idx === clampedIdx}
                    class={`cmd-palette-item${idx === clampedIdx ? " is-active" : ""}`}
                    onMouseEnter={() => setActiveIdx(idx)}
                    onClick={() => execute(idx)}
                  >
                    <span class="trunc cmd-palette-label">{item.label}</span>
                    {item.detail && (
                      <span class="trunc cmd-palette-detail mono">{item.detail}</span>
                    )}
                    {item.shortcut && <kbd>{item.shortcut}</kbd>}
                  </button>
                </div>
              );
            })
          )}
        </div>

        <div class="ui-row cmd-palette-footer">
          <span>
            <kbd>↑</kbd>
            <kbd>↓</kbd> {t("tl.cmd.hintNav")}
          </span>
          <span>
            <kbd>Enter</kbd> {t("tl.cmd.hintRun")}
          </span>
          <span>
            <kbd>Esc</kbd> {t("tl.cmd.hintClose")}
          </span>
        </div>
      </div>
    </div>
  );
}
