/**
 * Declarative Timeline status footer (`#status`).
 * Combines reactive connection/rate/measure status, 60fps ref-bound hover readout,
 * plugin-contributed status items, and notable target events trigger.
 */

import { useEffect, useRef } from "preact/hooks";
import { t } from "../../i18n";
import { bindHoverReadoutEl } from "../legend";
import type { TimelineStore } from "../store";

const NOTABLE_EVENT_KINDS = new Set([1, 3, 4, 6, 7]);

export function StatusFooter({ store }: { store: TimelineStore }) {
  void store.uiRev.value;
  void store.localeTick.value;
  void store.registry.version.value;

  const conn = store.connection.value;
  const notice = store.statusNotice.value;
  const rates = store.rates.value;
  const measure = store.measureText.value || t("tl.status.measureHint");
  const statusItems = store.registry.getStatusItems();
  const notableCount = store.state.allEvents.filter((e) => NOTABLE_EVENT_KINDS.has(e.kind)).length;

  const hoverRef = useRef<HTMLSpanElement>(null);
  useEffect(() => {
    bindHoverReadoutEl(hoverRef.current);
    return () => bindHoverReadoutEl(null);
  }, []);

  const dotCls =
    conn.tone === "connected" ? "connected" : conn.tone === "disconnected" ? "disconnected" : "";

  return (
    <footer id="status">
      <span id="connection" class="status-item">
        <span class={`status-dot ${dotCls}`} />
        {conn.text}
      </span>
      <span id="preview-note" role="status" class="status-item" hidden={!notice} title={notice}>
        {notice}
      </span>
      <span id="rates" class="status-item" title={rates.title}>
        {rates.text}
      </span>
      <span ref={hoverRef} id="hover-readout" class="status-item mono" />
      <span id="measure" class="status-item">
        {measure}
      </span>
      <span class="spacer" />
      {statusItems.map((item) => {
        const tone = item.tone ?? "neutral";
        return item.onClick ? (
          <button
            key={item.id}
            type="button"
            class={`mini-btn status-plugin-item tone-${tone}`}
            title={item.tooltip?.()}
            onClick={item.onClick}
          >
            {item.text()}
          </button>
        ) : (
          <span
            key={item.id}
            class={`status-item status-plugin-item tone-${tone}`}
            title={item.tooltip?.()}
          >
            {item.text()}
          </span>
        );
      })}
      <button
        type="button"
        id="events-btn"
        class="mini-btn status-events-btn"
        title={t("tl.events.title")}
        onClick={(e) => {
          e.stopPropagation();
          store.togglePopover("events");
        }}
      >
        {t("tl.events.btn", { count: notableCount })}
      </button>
    </footer>
  );
}
