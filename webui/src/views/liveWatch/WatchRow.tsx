import type { Signal } from "@preact/signals";
import { useEffect, useRef } from "preact/hooks";
import { KitIcon } from "../../kit/ui";
import type {
  TargetRunState,
  WatchColumnKey,
  WatchRowNode,
  WebviewToHostMessage,
} from "../../shared/liveWatchProtocol";
import {
  FORMAT_OPTIONS,
  FORMAT_SHORT_BY_KEY,
  formatScalarValue,
  formatTooltip,
  isEditableExprRow,
  isLocalRow,
  isLocalsGroup,
  isWritableValueRow,
  RATE_OPTIONS,
} from "./formatters";
import { watchFeedback } from "./watchFeedback";

const ICONS = {
  chevronR: "M4.5 2.5L8.5 6L4.5 9.5",
  chevronD: "M2.5 4.5L6 8.5L9.5 4.5",
  wave: "M1 8.5H3.5L5.2 3.5L7.6 12.5L9.5 6.5L11 8.5H15",
  mem: "M2.5 4H13.5M2.5 8H13.5M2.5 12H13.5M6 2.5V13.5M10 2.5V13.5",
  copy: "M5.5 5.5H12.5V13.5H5.5Z M3.5 10.5H2.5V2.5H9.5V3.5",
};

export interface RowSignalEntry {
  readonly row: Signal<WatchRowNode>;
  readonly freshPulse: Signal<number>;
}

export interface WatchRowProps {
  entry: RowSignalEntry;
  columns: WatchColumnKey[];
  connected: boolean;
  runState: TargetRunState;
  freshnessMs: number;
  selected: boolean;
  focused: boolean;
  revealFlash: boolean;
  dropAbove: boolean;
  editingField: "value" | "expr" | null;
  send: (msg: WebviewToHostMessage) => void;
  onEndEdit: (commit: boolean, value: string) => void;
}

function InlineEdit({
  defaultValue,
  onEnd,
}: {
  defaultValue: string;
  onEnd: (commit: boolean, value: string) => void;
}) {
  const ref = useRef<HTMLInputElement>(null);
  useEffect(() => {
    ref.current?.focus();
    ref.current?.select();
  }, []);
  return (
    <input
      ref={ref}
      class="lw-inline-input"
      type="text"
      defaultValue={defaultValue}
      onKeyDown={(e) => {
        e.stopPropagation();
        if (e.key === "Enter") onEnd(true, (e.target as HTMLInputElement).value);
        else if (e.key === "Escape") onEnd(false, "");
      }}
      onBlur={() => onEnd(false, "")}
    />
  );
}

export function WatchRowItem(props: WatchRowProps) {
  const row = props.entry.row.value;
  const pulse = props.entry.freshPulse.value;
  const localsGroup = isLocalsGroup(row);
  const local = isLocalRow(row);
  const formatted = localsGroup ? "" : formatScalarValue(row);
  const feedback = watchFeedback(row);
  const tip = [
    formatTooltip(row),
    feedback,
    row.capturedAtNs !== undefined ? `capturedAtNs: ${row.capturedAtNs}` : "",
  ]
    .filter(Boolean)
    .join("\n");

  let freshCls = "";
  let animDelay: string | undefined;
  if (props.connected && !row.error && !row.stale) {
    if (props.runState === "halted" && row.changedOnStop) freshCls = " is-stop-changed";
    else if (props.freshnessMs > 0 && row.lastChangedAtMs !== null) {
      const elapsed = row.elapsedMs ?? Math.max(0, Date.now() - row.lastChangedAtMs);
      if (elapsed < props.freshnessMs) {
        freshCls = pulse % 2 === 0 ? " is-fresh-a" : " is-fresh-b";
        animDelay = `-${Math.round(elapsed)}ms`;
      }
    }
  }

  const rowCls = [
    "lw-row",
    localsGroup && "lw-row-locals-group",
    local && "lw-row-local",
    row.stale && "is-stale",
    props.selected && "is-selected",
    props.focused && "is-focused",
    props.dropAbove && "is-drop-above",
    props.revealFlash && "is-reveal-flash",
  ]
    .filter(Boolean)
    .join(" ");

  return (
    <div class={rowCls} data-id={row.id} draggable={isEditableExprRow(row)}>
      <div
        class="lw-cell lw-cell-name"
        style={{ paddingLeft: `${7 + row.depth * 14}px` }}
        title={tip}
      >
        {props.editingField === "expr" ? (
          <InlineEdit defaultValue={row.expr} onEnd={props.onEndEdit} />
        ) : (
          <>
            {row.expandable ? (
              <button
                type="button"
                class="lw-toggle-btn"
                aria-label={row.expanded ? "Collapse" : "Expand"}
                onClick={(e) => {
                  e.stopPropagation();
                  props.send({ type: row.expanded ? "collapse" : "expand", id: row.id });
                }}
              >
                <KitIcon
                  path={row.expanded ? ICONS.chevronD : ICONS.chevronR}
                  size={12}
                  viewBox="0 0 12 12"
                />
              </button>
            ) : (
              <span class="lw-toggle-spacer" />
            )}
            {row.watchpoint && (
              <span class="lw-wp-dot" title={`Hardware data breakpoint (${row.watchpoint})`} />
            )}
            <span class="lw-text-trunc lw-mono">{row.name}</span>
            {row.plottable && (
              <span class="lw-hover-actions">
                <button
                  type="button"
                  class="lw-mini-icon-btn"
                  title="Add to Timeline (HSS)"
                  onClick={(e) => {
                    e.stopPropagation();
                    props.send({ type: "addToTimeline", exprs: [row.expr] });
                  }}
                >
                  <KitIcon path={ICONS.wave} size={13} />
                </button>
              </span>
            )}
          </>
        )}
      </div>

      <div
        class={`lw-cell lw-cell-value${isWritableValueRow(row) ? " is-writable" : ""}${row.error ? " is-error" : ""}`}
        title={tip}
      >
        {props.editingField === "value" ? (
          <InlineEdit defaultValue={formatted} onEnd={props.onEndEdit} />
        ) : (
          <>
            <span
              class={`lw-mono lw-val-text${freshCls}`}
              style={animDelay ? { animationDelay: animDelay } : undefined}
            >
              {formatted}
            </span>
            {feedback && (
              <small class="lw-feedback" role="status">
                {feedback}
              </small>
            )}
            {row.rawHex && !localsGroup && (
              <button
                type="button"
                class="lw-fmt-tag"
                title="Click to cycle display format"
                onClick={(e) => {
                  e.stopPropagation();
                  const idx = FORMAT_OPTIONS.findIndex((f) => f.key === row.format);
                  props.send({
                    type: "setFormat",
                    id: row.id,
                    format: FORMAT_OPTIONS[(idx + 1) % FORMAT_OPTIONS.length].key,
                  });
                }}
              >
                {FORMAT_SHORT_BY_KEY.get(row.format) ?? "auto"}
              </button>
            )}
          </>
        )}
      </div>

      {props.columns.map((col) => {
        if (col === "type") {
          const text = localsGroup
            ? ""
            : row.type
              ? `${row.type}${row.bitRange ? ` ${row.bitRange}` : ""}`
              : "—";
          return (
            <div key={col} class="lw-cell lw-cell-type">
              <span class="lw-text-trunc lw-mono" title={text}>
                {text}
              </span>
            </div>
          );
        }
        if (col === "address") {
          const text = localsGroup ? "" : row.address ? `${row.address}${row.bitRange ?? ""}` : "—";
          return (
            <div key={col} class="lw-cell lw-cell-addr">
              <span class="lw-text-trunc lw-mono" title={text}>
                {text}
              </span>
              {row.address && (
                <span class="lw-hover-actions">
                  <button
                    type="button"
                    class="lw-mini-icon-btn"
                    title="View in Memory"
                    onClick={(e) => {
                      e.stopPropagation();
                      if (row.address)
                        props.send({ type: "viewMemory", address: row.address, name: row.expr });
                    }}
                  >
                    <KitIcon path={ICONS.mem} size={13} />
                  </button>
                  <button
                    type="button"
                    class="lw-mini-icon-btn"
                    title="Copy Address"
                    onClick={(e) => {
                      e.stopPropagation();
                      if (row.address) props.send({ type: "copy", text: row.address });
                    }}
                  >
                    <KitIcon path={ICONS.copy} size={13} />
                  </button>
                </span>
              )}
            </div>
          );
        }
        return (
          <div key={col} class="lw-cell lw-cell-rate">
            {!localsGroup && !local ? (
              <select
                class="lw-rate-select"
                value={String(row.rateHz)}
                onChange={(e) =>
                  props.send({
                    type: "setRate",
                    ids: [row.id],
                    rateHz: Number((e.target as HTMLSelectElement).value),
                  })
                }
              >
                {RATE_OPTIONS.map((o) => (
                  <option key={o.value} value={String(o.value)}>
                    {o.label}
                  </option>
                ))}
              </select>
            ) : (
              <span class="lw-rate-dash">{localsGroup ? "" : row.stale ? "stale" : "—"}</span>
            )}
          </div>
        );
      })}
    </div>
  );
}
