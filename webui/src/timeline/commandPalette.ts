/**
 * Unified `Ctrl+K` / `Cmd+K` Command Palette for the Timeline workbench.
 *
 * Replaces scattered top-bar buttons with keyboard-first search across:
 * - Signals (live ELF symbol lookup via `symbols.complete`, RTT signals, recent history)
 * - Historical HLREC v3 Runs (instant switch to replay or back to live)
 * - Workbench commands (analysis, plugins, presets, export, layout, views, preferences)
 */

import type { Client } from "../client";
import { t } from "../i18n";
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

const byId = <T extends HTMLElement>(id: string) => document.getElementById(id) as T | null;

export function createCommandPalette(deps: CommandPaletteDeps): CommandPaletteController {
  const { client, state } = deps;
  const backdrop = byId("cmd-palette");
  const input = byId<HTMLInputElement>("cmd-palette-input");
  const listEl = byId("cmd-palette-list");

  let activeIdx = 0;
  let visibleItems: PaletteItem[] = [];
  let remoteSymbols: { name: string; type: string }[] = [];
  let symTimer: number | undefined;
  let querySeq = 0;

  function buildStaticItems(rawQuery: string): PaletteItem[] {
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

    for (const [href, labelKey, kw] of [
      ["/rtt", "nav.rtt", "rtt uart console logs 串口 日志"],
      ["/watch", "nav.watch", "watch live variables 监视 变量"],
      ["/info", "nav.info", "info memory map pack matrix 工程 内存"],
    ] as const) {
      items.push({
        id: `view:${href}`,
        group: gView,
        label: t(labelKey),
        keywords: kw,
        run: () => {
          const link = document.querySelector<HTMLAnchorElement>(`a[href^="${href}"]`);
          if (link) link.click();
          else window.location.href = href;
        },
      });
    }
    return items;
  }

  function renderList(): void {
    if (!listEl || !input) return;
    const raw = input.value;
    const filterQuery = raw.startsWith(">") ? raw.slice(1) : raw;
    visibleItems = filterPaletteItems(buildStaticItems(raw), filterQuery).slice(0, 32);
    if (activeIdx >= visibleItems.length) activeIdx = Math.max(0, visibleItems.length - 1);

    if (visibleItems.length === 0) {
      const empty = document.createElement("div");
      empty.className = "cmd-palette-empty";
      empty.textContent = t("tl.cmd.empty");
      listEl.replaceChildren(empty);
      return;
    }

    const frag = document.createDocumentFragment();
    let lastGroup = "";
    visibleItems.forEach((item, idx) => {
      if (item.group !== lastGroup) {
        lastGroup = item.group;
        const hdr = document.createElement("div");
        hdr.className = "cmd-palette-group";
        hdr.textContent = item.group;
        frag.append(hdr);
      }
      const btn = document.createElement("button");
      btn.type = "button";
      btn.role = "option";
      btn.className = `cmd-palette-item${idx === activeIdx ? " is-active" : ""}`;
      btn.setAttribute("aria-selected", String(idx === activeIdx));

      const lbl = document.createElement("span");
      lbl.className = "cmd-palette-label";
      lbl.textContent = item.label;
      btn.append(lbl);

      if (item.detail) {
        const det = document.createElement("span");
        det.className = "cmd-palette-detail mono";
        det.textContent = item.detail;
        btn.append(det);
      }
      if (item.shortcut) {
        const kbd = document.createElement("kbd");
        kbd.textContent = item.shortcut;
        btn.append(kbd);
      }
      btn.addEventListener("mouseenter", () => {
        activeIdx = idx;
        updateActiveClass();
      });
      btn.addEventListener("click", () => executeIndex(idx));
      frag.append(btn);
    });
    listEl.replaceChildren(frag);
  }

  function updateActiveClass(): void {
    if (!listEl) return;
    const rows = listEl.querySelectorAll<HTMLElement>(".cmd-palette-item");
    rows.forEach((row, i) => {
      const active = i === activeIdx;
      row.classList.toggle("is-active", active);
      row.setAttribute("aria-selected", String(active));
      if (active) row.scrollIntoView({ block: "nearest" });
    });
  }

  function executeIndex(idx: number): void {
    const item = visibleItems[idx];
    if (!item) return;
    close();
    void Promise.resolve(item.run()).catch(() => undefined);
  }

  function scheduleSymbolLookup(): void {
    if (symTimer !== undefined) window.clearTimeout(symTimer);
    const q = input?.value.trim() ?? "";
    if (q.length < 2 || q.startsWith(">")) {
      remoteSymbols = [];
      return;
    }
    const seq = ++querySeq;
    symTimer = window.setTimeout(() => {
      void client
        .call<{ items?: { name: string; type: string }[] }>("symbols.complete", {
          query: q,
          limit: 12,
        })
        .then((res) => {
          if (seq !== querySeq || !isOpen()) return;
          remoteSymbols = res.items ?? [];
          renderList();
        })
        .catch(() => undefined);
    }, 100);
  }

  function open(initialQuery = ""): void {
    if (!backdrop || !input) return;
    backdrop.hidden = false;
    input.value = initialQuery;
    activeIdx = 0;
    remoteSymbols = [];
    renderList();
    input.focus();
    input.select();
    scheduleSymbolLookup();
  }

  function close(): void {
    if (!backdrop) return;
    backdrop.hidden = true;
    remoteSymbols = [];
    if (symTimer !== undefined) {
      window.clearTimeout(symTimer);
      symTimer = undefined;
    }
  }

  function isOpen(): boolean {
    return Boolean(backdrop && !backdrop.hidden);
  }

  byId("cmd-palette-btn")?.addEventListener("click", () => open());
  backdrop?.addEventListener("mousedown", (e) => {
    if (e.target === backdrop) close();
  });
  input?.addEventListener("input", () => {
    activeIdx = 0;
    renderList();
    scheduleSymbolLookup();
  });
  input?.addEventListener("keydown", (e) => {
    if (e.key === "ArrowDown") {
      e.preventDefault();
      if (visibleItems.length > 0) {
        activeIdx = (activeIdx + 1) % visibleItems.length;
        updateActiveClass();
      }
    } else if (e.key === "ArrowUp") {
      e.preventDefault();
      if (visibleItems.length > 0) {
        activeIdx = (activeIdx - 1 + visibleItems.length) % visibleItems.length;
        updateActiveClass();
      }
    } else if (e.key === "Enter") {
      e.preventDefault();
      executeIndex(activeIdx);
    } else if (e.key === "Escape") {
      e.preventDefault();
      close();
    }
  });

  return { open, close, isOpen };
}
