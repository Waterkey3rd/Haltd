/**
 * Bottom-drawer renderer for derived `Span`, `Table`, and `DiagnosticCard` views
 * with bidirectional Timeline cursor synchronization, plus restricted sandboxed
 * iframe escape hatch for custom plugin UIs.
 */

import type { Client } from "../client";
import { getLocale } from "../i18n";
import {
  clearOfflineDerivedFromTimeline,
  isPluginRpcAllowed,
  nearestTableRowIndex,
} from "./derivedView";
import { formatSeconds } from "./math";
import type { TimelineState } from "./state";

export interface DerivedDrawerCallbacks {
  jumpToTime(tSec: number): void;
  focusSpan(startSec: number, endSec: number): void;
  onCleared(): void;
}

export interface PluginUiEntry {
  id: string;
  title: string;
  uiUrl: string;
  allowedRpcs: string[];
}

const MAX_TABLE_PAGE = 80;

function local(en: string, zh: string): string {
  return getLocale() === "zh-CN" ? zh : en;
}

export function updateDerivedBadge(state: TimelineState): void {
  const badge = document.getElementById("derived-badge-count");
  if (!badge) return;
  const ov = state.derivedOverlay;
  const count = ov
    ? ov.spans.length +
      ov.diagnostics.length +
      ov.tables.reduce((sum, tbl) => sum + tbl.rows.length, 0)
    : 0;
  badge.textContent = String(count);
}

/** Render the `#drawer-derived` pane synchronized with the main Timeline cursors. */
export function renderDerivedDrawer(
  state: TimelineState,
  callbacks: DerivedDrawerCallbacks,
  client?: Client,
  pluginPanels: readonly PluginUiEntry[] = [],
): void {
  updateDerivedBadge(state);
  const host = document.getElementById("drawer-derived");
  if (!host) return;
  const ov = state.derivedOverlay;

  if (!ov && pluginPanels.length === 0) {
    const empty = document.createElement("div");
    empty.className = "drawer-empty";
    empty.textContent = local(
      "No derived spans, tables, or diagnostic cards mounted. Attach a live operator or run Offline Analysis.",
      "尚未挂载派生区间、表格或诊断卡。挂载实时算子或运行离线分析后将直接联动主时间轴。",
    );
    host.replaceChildren(empty);
    return;
  }

  const frag = document.createDocumentFragment();

  if (ov) {
    // 1. Provenance header bar (Live/Tentative vs Sidecar Recompute + clear action)
    const bar = document.createElement("div");
    bar.className = "cursor-toolbar derived-toolbar";

    const badge = document.createElement("span");
    badge.className = `event-tag ${ov.tentative ? "halt" : "reload"}`;
    badge.textContent =
      ov.source === "live"
        ? local("LIVE · TENTATIVE", "实时 · 暂定")
        : ov.cacheHit
          ? local("OFFLINE · SIDECAR HIT", "离线 · 侧车命中")
          : local("OFFLINE · RECOMPUTE", "离线 · 复算");
    bar.append(badge);

    const meta = document.createElement("span");
    meta.className = "mono";
    const qualityBits = [ov.label];
    if (ov.lateArrivals > 0) qualityBits.push(`late=${ov.lateArrivals}`);
    if (ov.subscriberSkipped > 0) qualityBits.push(`skipped=${ov.subscriberSkipped}`);
    meta.textContent = qualityBits.join(" · ");
    bar.append(meta);

    const spacer = document.createElement("span");
    spacer.className = "spacer";
    bar.append(spacer);

    const clearBtn = document.createElement("button");
    clearBtn.type = "button";
    clearBtn.className = "mini-btn";
    clearBtn.textContent = local("Clear derived", "清除派生视图");
    clearBtn.onclick = () => {
      clearOfflineDerivedFromTimeline(state);
      callbacks.onCleared();
    };
    bar.append(clearBtn);
    frag.append(bar);

    // 2. Warnings
    for (const warn of ov.warnings) {
      const p = document.createElement("div");
      p.className = "derived-warn";
      p.textContent = warn;
      frag.append(p);
    }

    // 3. Clickable Spans strip -> aligns Cursor A/B and zooms main Timeline
    if (ov.spans.length > 0) {
      const strip = document.createElement("div");
      strip.className = "derived-spans-strip";
      for (const sp of ov.spans.slice(0, 64)) {
        const pill = document.createElement("button");
        pill.type = "button";
        pill.className = `mini-btn derived-span-pill sev-${sp.severity}`;
        pill.title = sp.detail;
        pill.textContent = `${sp.label} (${formatSeconds(sp.startSec)}..${formatSeconds(sp.endSec)})`;
        pill.onclick = () => callbacks.focusSpan(sp.startSec, sp.endSec);
        strip.append(pill);
      }
      frag.append(strip);
    }

    // 4. Strictly read-only DiagnosticCard list (never emits executable hardware actions)
    if (ov.diagnostics.length > 0) {
      const cardsWrap = document.createElement("div");
      cardsWrap.className = "derived-cards";
      for (const card of ov.diagnostics) {
        const art = document.createElement("article");
        art.className = `derived-card sev-${card.severity}`;
        const head = document.createElement("div");
        head.className = "derived-card-head";
        const strong = document.createElement("strong");
        strong.textContent = card.title;
        head.append(strong);
        if (card.tSec !== null) {
          const jump = document.createElement("button");
          jump.type = "button";
          jump.className = "mini-btn";
          jump.textContent = `@ ${formatSeconds(card.tSec)}`;
          const targetT = card.tSec;
          jump.onclick = () => callbacks.jumpToTime(targetT);
          head.append(jump);
        }
        const summary = document.createElement("p");
        summary.textContent = card.summary;
        art.append(head, summary);
        if (card.note) {
          const note = document.createElement("small");
          note.textContent = card.note;
          art.append(note);
        }
        cardsWrap.append(art);
      }
      frag.append(cardsWrap);
    }

    // 5. Bidirectional cursor-synced Tables
    const cursorSec = state.sampleCursor ?? state.cursorA;
    for (const tbl of ov.tables) {
      const details = document.createElement("details");
      details.open = true;
      details.className = "derived-table-section";
      const sum = document.createElement("summary");
      sum.textContent = `${tbl.name} (${tbl.rows.length})`;
      details.append(sum);

      const nearestIdx = nearestTableRowIndex(tbl.rows, cursorSec);
      const start =
        nearestIdx >= 0
          ? Math.max(0, Math.min(nearestIdx - 10, Math.max(0, tbl.rows.length - MAX_TABLE_PAGE)))
          : 0;
      const slice = tbl.rows.slice(start, start + MAX_TABLE_PAGE);

      const wrap = document.createElement("div");
      wrap.className = "derived-table-wrap";
      const table = document.createElement("table");
      table.className = "derived-table";
      const thead = document.createElement("thead");
      const htr = document.createElement("tr");
      const thT = document.createElement("th");
      thT.textContent = "t (s)";
      htr.append(thT);
      for (const col of tbl.columns) {
        const th = document.createElement("th");
        th.textContent = col;
        htr.append(th);
      }
      thead.append(htr);
      table.append(thead);

      const tbody = document.createElement("tbody");
      slice.forEach((row, offset) => {
        const absIdx = start + offset;
        const tr = document.createElement("tr");
        if (absIdx === nearestIdx) {
          tr.className = "is-cursor-row";
        }
        tr.title = local("Click to jump Timeline cursor here", "点击跳转主时间轴光标至此");
        tr.onclick = () => callbacks.jumpToTime(row.tSec);
        const tdT = document.createElement("td");
        tdT.className = "mono";
        tdT.textContent = row.tSec.toFixed(6);
        tr.append(tdT);
        for (const col of tbl.columns) {
          const td = document.createElement("td");
          const val = row.cells[col];
          td.textContent = val === undefined || val === null ? "—" : String(val);
          tr.append(td);
        }
        tbody.append(tr);
      });
      table.append(tbody);
      wrap.append(table);
      details.append(wrap);
      frag.append(details);
    }
  }

  // 6. Optional sandboxed iframe escape hatch buttons for plugins declaring `ui:`
  if (client && pluginPanels.length > 0) {
    const strip = document.createElement("div");
    strip.className = "derived-spans-strip";
    for (const p of pluginPanels) {
      const btn = document.createElement("button");
      btn.type = "button";
      btn.className = "mini-btn";
      btn.textContent = `${local("Plugin UI", "插件面板")}: ${p.title}`;
      btn.onclick = () => openSandboxedPluginDialog(client, p);
      strip.append(btn);
    }
    frag.append(strip);
  }

  host.replaceChildren(frag);
}

/**
 * Open a restricted `<iframe sandbox="allow-scripts">` dialog with manifest-scoped
 * `postMessage` RPC whitelisting (10% custom visualization escape hatch).
 */
export function openSandboxedPluginDialog(client: Client, panel: PluginUiEntry): void {
  const dialog = document.createElement("dialog");
  dialog.className = "run-analysis plugin-iframe-dialog";
  const header = document.createElement("header");
  const title = document.createElement("h2");
  title.textContent = panel.title;
  const closeBtn = document.createElement("button");
  closeBtn.type = "button";
  closeBtn.textContent = local("Close", "关闭");
  closeBtn.onclick = () => dialog.close();
  header.append(title, closeBtn);

  const iframe = document.createElement("iframe");
  iframe.setAttribute("sandbox", "allow-scripts");
  iframe.src = panel.uiUrl;
  iframe.style.width = "100%";
  iframe.style.height = "65vh";
  iframe.style.border = "0";
  dialog.append(header, iframe);

  const onMessage = async (event: MessageEvent) => {
    if (event.source !== iframe.contentWindow) return;
    const req = event.data as { id?: unknown; method?: string; params?: object } | null;
    if (!req || typeof req.method !== "string") return;
    if (!isPluginRpcAllowed(req.method, panel.allowedRpcs)) {
      iframe.contentWindow?.postMessage(
        { id: req.id, error: `RPC ${req.method} is not declared in plugin manifest` },
        "*",
      );
      return;
    }
    try {
      const result = await client.call(req.method, req.params ?? {});
      iframe.contentWindow?.postMessage({ id: req.id, result }, "*");
    } catch (err) {
      iframe.contentWindow?.postMessage(
        { id: req.id, error: err instanceof Error ? err.message : String(err) },
        "*",
      );
    }
  };
  window.addEventListener("message", onMessage);
  dialog.onclose = () => {
    window.removeEventListener("message", onMessage);
    dialog.remove();
  };
  document.body.append(dialog);
  dialog.showModal();
}

/** Paint derived operator highlight spans directly onto a main Timeline track overlay canvas. */
export function drawDerivedSpansOverlay(
  context: CanvasRenderingContext2D,
  state: TimelineState,
  min: number,
  max: number,
  top: number,
  height: number,
  dpr: number,
  toX: (t: number) => number,
  drawBadge: (
    ctx: CanvasRenderingContext2D,
    x: number,
    y: number,
    text: string,
    bg: string,
    fg: string,
  ) => void,
): void {
  const spans = state.derivedOverlay?.spans;
  if (!spans || spans.length === 0) return;
  const theme = state.canvasTheme;
  for (const sp of spans) {
    if (sp.endSec < min || sp.startSec > max) continue;
    const x0 = toX(Math.max(sp.startSec, min));
    const x1 = toX(Math.min(sp.endSec, max));
    const w = Math.max(3 * dpr, x1 - x0);
    const accent =
      sp.severity === "error"
        ? theme.faultColor
        : sp.severity === "warn"
          ? theme.haltStroke
          : theme.samplingColor;
    context.save();
    context.globalAlpha = 0.16;
    context.fillStyle = accent;
    context.fillRect(x0, top, w, height);
    context.globalAlpha = 0.92;
    context.fillRect(x0, top, w, Math.max(2, 2.5 * dpr));
    context.restore();
    if (w > 46 * dpr) {
      drawBadge(context, x0 + w / 2, top + 18 * dpr, sp.label, accent, "#ffffff");
    }
  }
}
