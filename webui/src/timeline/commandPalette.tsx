/**
 * Declarative Preact + Signals `Ctrl+K` / `Cmd+K` Command Palette.
 *
 * Unifies signal search (`symbols.complete` + RTT + history), historical Runs,
 * SPA surface switching, split-pane docking, and all low-frequency commands.
 */

import { type Signal, signal } from "@preact/signals";
import { render } from "preact";
import { useEffect, useMemo, useRef, useState } from "preact/hooks";
import type { Client } from "../client";
import { t } from "../i18n";
import type { SplitSurface, WorkbenchSurface } from "../workbench/surface";
import type { RunEntry } from "./runHistory";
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

/** Case-insensitive subsequence/token matcher scored for fast command ranking. */
export function matchPaletteScore(
  item: Pick<PaletteItem, "label" | "detail" | "keywords">,
  query: string,
): number {
  const q = query.trim().toLowerCase();
  if (!q) return 1;
  const hay = `${item.label} ${item.detail ?? ""} ${item.keywords ?? ""}`.toLowerCase();
  const tokens = q.split(/\s+/).filter(Boolean);
  let score = 0;
  for (const tok of tokens) {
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
  const items: PaletteItem[] = [];
  const q = rawQuery.trim();
  const gSig = t("tl.cmd.groupSignals");
  const gRun = t("tl.cmd.groupRuns");
  const gAct = t("tl.cmd.groupActions");
  const gView = t("tl.cmd.groupViews");

  if (q.length > 0 && !q.startsWith(">")) {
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

  items.push(
    {
      id: "act:follow",
      group: gAct,
      label: t("tl.follow.title"),
      shortcut: "Space",
      keywords: "follow pause live 跟随 暂停",
      run: () => document.getElementById("follow")?.click(),
    },
    {
      id: "act:record",
      group: gAct,
      label: t("tl.record.title"),
      keywords: "record hlrec 录制",
      run: () => document.getElementById("record")?.click(),
    },
    {
      id: "act:fit",
      group: gAct,
      label: t("tl.fit.title"),
      shortcut: "Ctrl+0",
      keywords: "fit zoom all history 缩放 适配",
      run: () => deps.onFitHistory(),
    },
    {
      id: "act:fft",
      group: gAct,
      label: t("tl.axis.fft"),
      detail: t("tl.axis.fftTitle"),
      keywords: "fft spectrum frequency thd 频谱",
      run: () => deps.onOpenFft?.(),
    },
    {
      id: "act:analysis",
      group: gAct,
      label: t("tl.preview.analysis"),
      keywords: "offline analysis operator diff decode 离线分析 算子",
      run: () => deps.onOpenAnalysis(),
    },
    {
      id: "act:plugins",
      group: gAct,
      label: t("tl.plugins.label"),
      detail: t("tl.plugins.title"),
      keywords: "plugins uart fft parser source 插件",
      run: () => deps.onOpenPlugins(),
    },
    {
      id: "act:presets",
      group: gAct,
      label: t("tl.presets.heading"),
      keywords: "presets layout save load 预设",
      run: () => deps.onOpenPresets(),
    },
    {
      id: "act:export",
      group: gAct,
      label: t("tl.export.label"),
      keywords: "export csv 导出",
      run: () => deps.onOpenExport(),
    },
    {
      id: "act:png",
      group: gAct,
      label: t("tl.snapshot.title"),
      keywords: "png snapshot screenshot 截图",
      run: () => document.getElementById("snapshot")?.click(),
    },
    {
      id: "act:layout",
      group: gAct,
      label: t("tl.layout.title"),
      keywords: "grouped split lanes 分轨 合轨",
      run: () => document.getElementById("layout-mode")?.click(),
    },
    {
      id: "act:bands",
      group: gAct,
      label: t("tl.bands.title"),
      keywords: "bands envelope min max 包络",
      run: () => document.getElementById("toggle-band")?.click(),
    },
    {
      id: "act:bundle",
      group: gAct,
      label: t("tl.preview.bundle"),
      keywords: "bundle compat 离线包 兼容",
      run: () => deps.onOpenBundle(),
    },
    {
      id: "act:tools",
      group: gAct,
      label: t("tl.preview.tools"),
      keywords: "controlled tool sweep 受控工具",
      run: () => deps.onOpenTools(),
    },
    {
      id: "act:lang",
      group: gAct,
      label: t("nav.langToggle"),
      keywords: "language english chinese 语言 中文",
      run: () => deps.onToggleLanguage(),
    },
    {
      id: "act:help",
      group: gAct,
      label: t("tl.help.heading"),
      shortcut: "?",
      keywords: "help shortcuts keyboard 快捷键 帮助",
      run: () => deps.onToggleHelp(),
    },
  );

  for (const [surface, labelKey, kw] of [
    ["timeline", "nav.timeline", "timeline waveform oscilloscope 波形 时间轴"],
    ["console", "nav.rtt", "rtt uart console logs 串口 日志"],
    ["watch", "nav.watch", "watch live variables 监视 变量"],
    ["info", "nav.info", "info memory map pack matrix 工程 内存"],
  ] as const) {
    items.push({
      id: `view:${surface}`,
      group: gView,
      label: t(labelKey),
      keywords: kw,
      run: () => deps.onSelectSurface?.(surface),
    });
  }
  if (deps.onSetSplit) {
    items.push(
      {
        id: "view:split-console",
        group: gView,
        label: t("wb.split.console"),
        keywords: "split pane console rtt uart 分屏 串口",
        run: () => deps.onSetSplit?.("console"),
      },
      {
        id: "view:split-watch",
        group: gView,
        label: t("wb.split.watch"),
        keywords: "split pane watch live variables 分屏 变量",
        run: () => deps.onSetSplit?.("watch"),
      },
      {
        id: "view:split-off",
        group: gView,
        label: t("wb.split.off"),
        keywords: "single pane unsplit 单屏",
        run: () => deps.onSetSplit?.(null),
      },
    );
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
      if (cardRef.current && e.target instanceof Node && !cardRef.current.contains(e.target)) {
        onClose();
      }
    };
    window.addEventListener("mousedown", onDown);
    return () => window.removeEventListener("mousedown", onDown);
  }, [open, onClose]);

  useEffect(() => {
    if (!open) {
      setRemoteSymbols([]);
      return;
    }
    setQuery(initialQuery);
    setActiveIdx(0);
    setRemoteSymbols([]);
    window.requestAnimationFrame(() => {
      inputRef.current?.focus();
      inputRef.current?.select();
    });
  }, [open, initialQuery, seq]);

  useEffect(() => {
    if (!open) return;
    const q = query.trim();
    if (q.length < 2 || q.startsWith(">")) {
      setRemoteSymbols([]);
      return;
    }
    let cancelled = false;
    const timer = window.setTimeout(() => {
      void deps.client
        .call<{ items?: { name: string; type: string }[] }>("symbols.complete", {
          query: q,
          limit: 12,
        })
        .then((res) => {
          if (!cancelled) setRemoteSymbols(res.items ?? []);
        })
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

  const clampedIdx = visibleItems.length === 0 ? 0 : Math.min(activeIdx, visibleItems.length - 1);

  if (!open) return null;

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
          <svg
            class="icon"
            viewBox="0 0 16 16"
            fill="none"
            stroke="currentColor"
            stroke-width="1.5"
            stroke-linecap="round"
            aria-hidden="true"
          >
            <circle cx="7" cy="7" r="4.5" />
            <path d="M10.5 10.5 14 14" />
          </svg>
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
                  {showGroup ? <div class="cmd-palette-group">{item.group}</div> : null}
                  <button
                    type="button"
                    role="option"
                    aria-selected={idx === clampedIdx}
                    class={`cmd-palette-item${idx === clampedIdx ? " is-active" : ""}`}
                    onMouseEnter={() => setActiveIdx(idx)}
                    onClick={() => execute(idx)}
                  >
                    <span class="cmd-palette-label">{item.label}</span>
                    {item.detail ? (
                      <span class="cmd-palette-detail mono">{item.detail}</span>
                    ) : null}
                    {item.shortcut ? <kbd>{item.shortcut}</kbd> : null}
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

  const host = typeof document !== "undefined" ? document.getElementById("cmd-palette-host") : null;
  if (host) {
    render(<CommandPaletteModal deps={deps} openSig={openSig} onClose={close} />, host);
  }
  if (typeof document !== "undefined") {
    document.getElementById("cmd-palette-btn")?.addEventListener("click", () => open());
  }

  return {
    open,
    close,
    isOpen: () => openSig.peek().open,
  };
}
