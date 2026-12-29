/**
 * Bottom-drawer renderer for derived `Span`, `Table`, and `DiagnosticCard` views
 * with bidirectional Timeline cursor synchronization and preserved scroll/collapse state.
 */

import type { Client } from "../client";
import { t } from "../i18n";
import { DerivedTable } from "./derivedTable";
import { clearOfflineDerivedFromTimeline } from "./derivedView";
import { formatSeconds, spanSeconds } from "./math";
import { openSandboxedPluginDialog, type PluginUiEntry } from "./pluginHost";
import type { TimelineState } from "./state";

export type { PluginUiEntry };

export interface DerivedDrawerCallbacks {
  jumpToTime(tSec: number): void;
  focusSpan(startSec: number, endSec: number): void;
  onCleared(): void;
}

const tables = new WeakMap<HTMLElement, Map<string, DerivedTable>>();
const openCardDetails = new WeakMap<HTMLElement, Set<string>>();

/** Key tables by `(source, table.id)` so attaching/detaching another live operator
 * preserves scroll, filter, and collapse state on unchanged operators' tables. */
export function tableKey(source: string, id: string): string {
  return JSON.stringify([source, id]);
}

export function syncDerivedCursor(state: TimelineState): void {
  const host = document.getElementById("drawer-derived");
  const ov = state.derivedOverlay;
  if (!host || host.hidden || !ov) return;
  const mounted = tables.get(host);
  for (const model of ov.tables) {
    mounted
      ?.get(tableKey(ov.source, model.id))
      ?.update(
        model,
        state.sampleCursor ?? state.cursorA,
        state.viewEnd - spanSeconds(state.division),
        state.viewEnd,
      );
  }
}

export function syncDerivedViewport(state: TimelineState): void {
  const host = document.getElementById("drawer-derived");
  if (!host || host.hidden) return;
  for (const table of tables.get(host)?.values() ?? []) {
    table.updateRange(state.viewEnd - spanSeconds(state.division), state.viewEnd);
  }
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
  if (!host || host.hidden) return;
  const ov = state.derivedOverlay;

  const dialogPanels = pluginPanels.filter((p) => p.slot !== "drawer");

  if (!ov && dialogPanels.length === 0) {
    const empty = document.createElement("div");
    empty.className = "drawer-empty";
    empty.textContent = t("tl.derived.empty");
    tables.delete(host);
    openCardDetails.delete(host);
    host.replaceChildren(empty);
    return;
  }

  const previous = tables.get(host);
  const expandedCards = openCardDetails.get(host) ?? new Set<string>();
  openCardDetails.set(host, expandedCards);
  const prevSpansStrip = host.querySelector<HTMLElement>(".derived-spans-strip");
  const prevSpansScrollTop = prevSpansStrip?.scrollTop ?? 0;

  const next = new Map<string, DerivedTable>();
  const scrollTop = host.scrollTop;
  const frag = document.createDocumentFragment();
  let nextSpansStrip: HTMLElement | null = null;

  if (ov) {
    // 1. Provenance header bar (Live/Tentative vs Sidecar Recompute + clear action)
    const bar = document.createElement("div");
    bar.className = "cursor-toolbar derived-toolbar";

    const badge = document.createElement("span");
    badge.className = `event-tag ${ov.tentative ? "halt" : "reload"}`;
    badge.textContent =
      ov.source === "live"
        ? ov.tentative
          ? t("tl.derived.liveTentative")
          : t("tl.derived.live")
        : ov.cacheHit
          ? t("tl.derived.sidecarHit")
          : t("tl.derived.recompute");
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
    clearBtn.textContent = t("tl.derived.clear");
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
      for (const sp of ov.spans) {
        const pill = document.createElement("button");
        pill.type = "button";
        pill.className = `mini-btn derived-span-pill sev-${sp.severity}`;
        pill.title = sp.detail;
        pill.textContent = `${sp.label} (${formatSeconds(sp.startSec)}..${formatSeconds(sp.endSec)})`;
        pill.onclick = () => callbacks.focusSpan(sp.startSec, sp.endSec);
        strip.append(pill);
      }
      nextSpansStrip = strip;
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
        if (card.evidence?.length || Object.keys(card.metrics ?? {}).length) {
          const details = document.createElement("details");
          const cardKey = `${ov.source}:${card.id}`;
          details.open = expandedCards.has(cardKey);
          details.ontoggle = () => {
            if (details.open) expandedCards.add(cardKey);
            else expandedCards.delete(cardKey);
          };
          const label = document.createElement("summary");
          label.textContent = t("tl.derived.metricsEvidence");
          const pre = document.createElement("pre");
          pre.textContent = JSON.stringify(
            { metrics: card.metrics, evidence: card.evidence },
            null,
            2,
          );
          details.append(label, pre);
          art.append(details);
        }
        cardsWrap.append(art);
      }
      frag.append(cardsWrap);
    }

    // 5. Bidirectional cursor-synced Tables
    const cursorSec = state.sampleCursor ?? state.cursorA;
    for (const tbl of ov.tables) {
      const key = tableKey(ov.source, tbl.id);
      const table = previous?.get(key) ?? new DerivedTable(callbacks.jumpToTime);
      table.update(tbl, cursorSec, state.viewEnd - spanSeconds(state.division), state.viewEnd);
      next.set(key, table);
      frag.append(table.element);
    }
  }

  // 6. Optional sandboxed iframe dialog buttons for plugins declaring `slot: dialog | panel`
  if (client && dialogPanels.length > 0) {
    const strip = document.createElement("div");
    strip.className = "derived-spans-strip";
    for (const p of dialogPanels) {
      const btn = document.createElement("button");
      btn.type = "button";
      btn.className = "mini-btn";
      btn.textContent = `${t("tl.derived.pluginUi")}: ${p.title}`;
      btn.onclick = () => openSandboxedPluginDialog(client, state, p, callbacks);
      strip.append(btn);
    }
    frag.append(strip);
  }

  host.replaceChildren(frag);
  tables.set(host, next);
  host.scrollTop = scrollTop;
  if (nextSpansStrip) nextSpansStrip.scrollTop = prevSpansScrollTop;
  for (const table of next.values()) table.restoreScroll();
}
