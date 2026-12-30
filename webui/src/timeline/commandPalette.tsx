/**
 * Declarative Preact + Signals `Ctrl+K` / `Cmd+K` Command Palette.
 */

import { type Signal, signal } from "@preact/signals";
import { render } from "preact";
import { useEffect, useMemo, useRef, useState } from "preact/hooks";
import type { Client } from "../client";
import { t } from "../i18n";
import { KitIcon } from "../kit/ui";
import type { RunEntry } from "../protocol";
import type { SplitSurface, WorkbenchSurface } from "../workbench/surface";
import { byId } from "./dom";
import type { TimelineState } from "./state";

export interface PaletteItem {
  id: string;
  group: string;
  label: string;
  detail?: string;
  shortcut?: string;
  keywords?: string;
  run: () => void | Promise<void>;
}

export interface CommandPaletteDeps {
  readonly client: Client;
  readonly state: TimelineState;
  getRuns(): readonly RunEntry[];
  onAddExpression(expr: string, mode?: "auto" | "rtt"): Promise<void>;
  onSelectSource(target: string): Promise<void>;
  onOpenPresets(): void;
  onOpenExport(): void;
  onOpenAnalysis(): void;
  onOpenBundle(): void;
  onOpenTools(): void;
  onOpenPlugins(): void;
  onFitHistory(): void;
  onSelectSurface?(surface: WorkbenchSurface): void;
  onSetSplit?(split: SplitSurface): void;
  onOpenFft?(): void;
  onToggleHelp(): void;
  onToggleLanguage(): void;
}

export interface CommandPaletteController {
  open(initialQuery?: string): void;
  close(): void;
  isOpen(): boolean;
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
  deps: CommandPaletteDeps,
  rawQuery: string,
  remoteSymbols: readonly { name: string; type: string }[],
): PaletteItem[] {
  const { state } = deps;
  const q = rawQuery.trim();
  const gSig = t("tl.cmd.groupSignals");
  const gRun = t("tl.cmd.groupRuns");
  const gAct = t("tl.cmd.groupActions");
  const gView = t("tl.cmd.groupViews");
  const items: PaletteItem[] = [];

  if (q && !q.startsWith(">")) {
    items.push({
      id: `add-raw:${q}`,
      group: gSig,
      label: t("tl.cmd.addExpr", { expr: q }),
      shortcut: "Enter",
      keywords: q,
      run: () => deps.onAddExpression(q, "auto"),
    });
  }
  for (const sym of remoteSymbols) {
    items.push({
      id: `sym:${sym.name}`,
      group: gSig,
      label: sym.name,
      detail: sym.type,
      keywords: `${sym.name} ${sym.type} symbol elf`,
      run: () => deps.onAddExpression(sym.name, "auto"),
    });
  }
  for (const sig of state.rttSignals.slice(0, 12)) {
    items.push({
      id: `rtt:${sig.name}`,
      group: gSig,
      label: sig.name,
      detail: "RTT",
      keywords: `rtt signal ${sig.name}`,
      run: () => deps.onAddExpression(sig.name, "rtt"),
    });
  }
  if (!q) {
    for (const expr of state.exprHistory.slice(0, 4)) {
      items.push({
        id: `hist:${expr}`,
        group: gSig,
        label: expr,
        detail: "Recent",
        keywords: expr,
        run: () => deps.onAddExpression(expr, "auto"),
      });
    }
  }

  if (state.offlineView) {
    items.push({
      id: "run:live",
      group: gRun,
      label: t("tl.cmd.returnLive"),
      keywords: "live target back return 实时 返回",
      run: () => deps.onSelectSource("live"),
    });
  }
  for (const run of deps.getRuns().slice(0, 8)) {
    const date = run.modifiedUnixMs ? new Date(run.modifiedUnixMs).toLocaleString() : "";
    items.push({
      id: `run:${run.dir}`,
      group: gRun,
      label: `${run.runId.slice(-8)} · ${date}`,
      detail: run.runId,
      keywords: `replay history run hlrec 回放 历史 ${run.runId}`,
      run: () => deps.onSelectSource(run.dir),
    });
  }

  const actions: ReadonlyArray<[string, TKey, string, () => void, TKey?, string?]> = [
    [
      "act:follow",
      "tl.follow.title",
      "follow pause live 跟随 暂停",
      () => byId("follow")?.click(),
      undefined,
      "Space",
    ],
    ["act:record", "tl.record.title", "record hlrec 录制", () => byId("record")?.click()],
    [
      "act:fit",
      "tl.fit.title",
      "fit zoom all history 缩放 适配",
      () => deps.onFitHistory(),
      undefined,
      "Ctrl+0",
    ],
    [
      "act:fft",
      "tl.axis.fft",
      "fft spectrum frequency thd 频谱",
      () => deps.onOpenFft?.(),
      "tl.axis.fftTitle",
    ],
    [
      "act:analysis",
      "tl.preview.analysis",
      "offline analysis operator diff decode 离线分析 算子",
      deps.onOpenAnalysis,
    ],
    [
      "act:plugins",
      "tl.plugins.label",
      "plugins uart fft parser source 插件",
      deps.onOpenPlugins,
      "tl.plugins.title",
    ],
    ["act:presets", "tl.presets.heading", "presets layout save load 预设", deps.onOpenPresets],
    ["act:export", "tl.export.label", "export csv 导出", deps.onOpenExport],
    [
      "act:png",
      "tl.snapshot.title",
      "png snapshot screenshot 截图",
      () => byId("snapshot")?.click(),
    ],
    [
      "act:layout",
      "tl.layout.title",
      "grouped split lanes 分轨 合轨",
      () => byId("layout-mode")?.click(),
    ],
    [
      "act:bands",
      "tl.bands.title",
      "bands envelope min max 包络",
      () => byId("toggle-band")?.click(),
    ],
    ["act:bundle", "tl.preview.bundle", "bundle compat 离线包 兼容", deps.onOpenBundle],
    ["act:tools", "tl.preview.tools", "controlled tool sweep 受控工具", deps.onOpenTools],
    ["act:lang", "nav.langToggle", "language english chinese 语言 中文", deps.onToggleLanguage],
    [
      "act:help",
      "tl.help.heading",
      "help shortcuts keyboard 快捷键 帮助",
      deps.onToggleHelp,
      undefined,
      "?",
    ],
  ];
  for (const [id, labelKey, keywords, run, detailKey, shortcut] of actions) {
    items.push({
      id,
      group: gAct,
      label: t(labelKey),
      ...(detailKey ? { detail: t(detailKey) } : {}),
      ...(shortcut ? { shortcut } : {}),
      keywords,
      run,
    });
  }

  for (const [surface, labelKey, keywords] of [
    ["timeline", "nav.timeline", "timeline waveform oscilloscope 波形 时间轴"],
    ["console", "nav.rtt", "rtt uart console logs 串口 日志"],
    ["watch", "nav.watch", "watch live variables 监视 变量"],
    ["info", "nav.info", "info memory map pack matrix 工程 内存"],
  ] as const) {
    items.push({
      id: `view:${surface}`,
      group: gView,
      label: t(labelKey),
      keywords,
      run: () => deps.onSelectSurface?.(surface),
    });
  }
  if (deps.onSetSplit) {
    for (const [id, split, labelKey, keywords] of [
      [
        "view:split-console",
        "console",
        "wb.split.console",
        "split pane console rtt uart 分屏 串口",
      ],
      ["view:split-watch", "watch", "wb.split.watch", "split pane watch live variables 分屏 变量"],
      ["view:split-off", null, "wb.split.off", "single pane unsplit 单屏"],
    ] as const) {
      items.push({
        id,
        group: gView,
        label: t(labelKey),
        keywords,
        run: () => deps.onSetSplit?.(split),
      });
    }
  }
  return items;
}

function CommandPaletteModal(props: {
  deps: CommandPaletteDeps;
  openSig: Signal<{ open: boolean; initialQuery: string; seq: number }>;
  onClose: () => void;
}) {
  const { deps, openSig, onClose } = props;
  const { open, initialQuery, seq } = openSig.value;
  const [query, setQuery] = useState("");
  const [activeIdx, setActiveIdx] = useState(0);
  const [remoteSymbols, setRemoteSymbols] = useState<{ name: string; type: string }[]>([]);
  const inputRef = useRef<HTMLInputElement>(null);
  const cardRef = useRef<HTMLDivElement>(null);

  useEffect(() => {
    if (!open) return;
    const onDown = (e: MouseEvent) => {
      if (cardRef.current && e.target instanceof Node && !cardRef.current.contains(e.target))
        onClose();
    };
    window.addEventListener("mousedown", onDown);
    return () => window.removeEventListener("mousedown", onDown);
  }, [open, onClose]);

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
      void deps.client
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
  }, [deps.client, open, query]);

  const visibleItems = useMemo(() => {
    if (!open) return [];
    const filterQ = query.startsWith(">") ? query.slice(1) : query;
    return filterPaletteItems(buildPaletteItems(deps, query, remoteSymbols), filterQ).slice(0, 32);
  }, [deps, open, query, remoteSymbols]);

  if (!open) return null;
  const clampedIdx = visibleItems.length === 0 ? 0 : Math.min(activeIdx, visibleItems.length - 1);
  const execute = (idx: number) => {
    const item = visibleItems[idx];
    if (!item) return;
    onClose();
    void Promise.resolve(item.run()).catch(() => undefined);
  };

  let lastGroup = "";
  return (
    <div id="cmd-palette" class="modal-backdrop cmd-palette-backdrop">
      <div
        ref={cardRef}
        class="cmd-palette-card"
        role="dialog"
        aria-modal="true"
        aria-label={t("tl.cmd.title")}
      >
        <div class="cmd-palette-input-row">
          <KitIcon
            path="M7 2.5a4.5 4.5 0 1 0 0 9 4.5 4.5 0 0 0 0-9zM10.5 10.5L14 14"
            size={14}
            class="icon"
          />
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
              if (e.key === "ArrowDown" && visibleItems.length > 0) {
                e.preventDefault();
                setActiveIdx((i) => (i + 1) % visibleItems.length);
              } else if (e.key === "ArrowUp" && visibleItems.length > 0) {
                e.preventDefault();
                setActiveIdx((i) => (i - 1 + visibleItems.length) % visibleItems.length);
              } else if (e.key === "Enter") {
                e.preventDefault();
                execute(clampedIdx);
              } else if (e.key === "Escape") {
                e.preventDefault();
                onClose();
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
                    <span class="cmd-palette-label">{item.label}</span>
                    {item.detail && <span class="cmd-palette-detail mono">{item.detail}</span>}
                    {item.shortcut && <kbd>{item.shortcut}</kbd>}
                  </button>
                </div>
              );
            })
          )}
        </div>

        <div class="cmd-palette-footer">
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

export function createCommandPalette(deps: CommandPaletteDeps): CommandPaletteController {
  const openSig = signal({ open: false, initialQuery: "", seq: 0 });
  const close = () => {
    openSig.value = { ...openSig.peek(), open: false };
  };
  const open = (initialQuery = "") => {
    const prev = openSig.peek();
    openSig.value = { open: true, initialQuery, seq: prev.seq + 1 };
  };

  if (typeof document !== "undefined") {
    const host = byId("cmd-palette-host");
    if (host) render(<CommandPaletteModal deps={deps} openSig={openSig} onClose={close} />, host);
    byId("cmd-palette-btn")?.addEventListener("click", () => open());
  }
  return { open, close, isOpen: () => openSig.peek().open };
}
