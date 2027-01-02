import { useEffect, useRef } from "preact/hooks";
import { KIT_ICONS, KitIcon } from "../../kit/ui";
import type { TargetRunState, WatchColumnKey } from "../../shared/liveWatchProtocol";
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
import type { RowSignalEntry, WatchStore } from "./watchStore";

const ICON_WAVE = "M1 8.5H3.5L5.2 3.5L7.6 12.5L9.5 6.5L11 8.5H15";
const ICON_MEM = "M2.5 4H13.5M2.5 8H13.5M2.5 12H13.5M6 2.5V13.5M10 2.5V13.5";

function InlineEdit(props: {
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
      defaultValue={props.defaultValue}
      onKeyDown={(e) => {
        e.stopPropagation();
        if (e.key === "Enter") props.onEnd(true, (e.target as HTMLInputElement).value);
        else if (e.key === "Escape") props.onEnd(false, "");
      }}
      onBlur={() => props.onEnd(false, "")}
    />
  );
}

const MiniBtn = (props: { icon: string; title: string; size?: number; onClick: () => void }) => (
  <button
    type="button"
    class="lw-icon-btn"
    title={props.title}
    aria-label={props.title}
    onClick={(e) => {
      e.stopPropagation();
      props.onClick();
    }}
  >
    <KitIcon path={props.icon} size={props.size ?? 13} />
  </button>
);

export function WatchRowItem(props: {
  store: WatchStore;
  entry: RowSignalEntry;
  columns: WatchColumnKey[];
  connected: boolean;
  runState: TargetRunState;
  selected: boolean;
  focused: boolean;
  revealFlash: boolean;
  dropAbove: boolean;
  editingField: "value" | "expr" | null;
  onEndEdit: (commit: boolean, value: string) => void;
}) {
  const { store } = props;
  const row = props.entry.row.value;
  const element = useRef<HTMLDivElement>(null);
  useEffect(
    () => (element.current ? store.observeRow(element.current, row.id) : undefined),
    [store, row.id],
  );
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
    else if (store.freshnessMs > 0 && row.lastChangedAtMs !== null) {
      const elapsed = row.elapsedMs ?? Math.max(0, Date.now() - row.lastChangedAtMs);
      if (elapsed < store.freshnessMs) {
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
    <div ref={element} class={rowCls} data-id={row.id} draggable={isEditableExprRow(row)}>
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
              <MiniBtn
                icon={row.expanded ? KIT_ICONS.chevronDown : KIT_ICONS.chevronRight}
                size={12}
                title={row.expanded ? "Collapse" : "Expand"}
                onClick={() => (row.expanded ? store.collapse(row.id) : store.expand(row.id))}
              />
            ) : (
              <span style="width:16px;flex-shrink:0" />
            )}
            {row.watchpoint && (
              <span class="lw-wp-dot" title={`Hardware data breakpoint (${row.watchpoint})`} />
            )}
            <span class="trunc mono" style="flex:1;font-size:11.5px">
              {row.name}
            </span>
            {row.plottable && (
              <span class="lw-hover-actions">
                <MiniBtn
                  icon={ICON_WAVE}
                  title="Add to Timeline (HSS)"
                  onClick={() => store.addToTimeline([row.expr])}
                />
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
          <InlineEdit defaultValue={row.value} onEnd={props.onEndEdit} />
        ) : (
          <>
            <span
              class={`mono trunc lw-val-text${freshCls}`}
              style={animDelay ? { animationDelay: animDelay } : undefined}
            >
              {formatted}
            </span>
            {feedback && (
              <small class="trunc lw-feedback" role="status">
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
                  store.setFormat(row.id, FORMAT_OPTIONS[(idx + 1) % FORMAT_OPTIONS.length].key);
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
            <div key={col} class="lw-cell lw-meta-cell">
              <span class="trunc mono" title={text}>
                {text}
              </span>
            </div>
          );
        }
        if (col === "address") {
          const text = localsGroup ? "" : row.address ? `${row.address}${row.bitRange ?? ""}` : "—";
          return (
            <div key={col} class="lw-cell lw-meta-cell">
              <span class="trunc mono" style="flex:1" title={text}>
                {text}
              </span>
              {row.address && (
                <span class="lw-hover-actions">
                  <MiniBtn
                    icon={ICON_MEM}
                    title="View in Memory"
                    onClick={() => row.address && store.viewMemory(row.address, row.expr)}
                  />
                  <MiniBtn
                    icon={KIT_ICONS.copy}
                    title="Copy Address"
                    onClick={() => row.address && store.copy(row.address)}
                  />
                </span>
              )}
            </div>
          );
        }
        return (
          <div key={col} class="lw-cell lw-meta-cell">
            {!localsGroup && !local ? (
              <select
                class="lw-rate-select"
                value={String(row.rateHz)}
                onChange={(e) =>
                  store.setRate([row.id], Number((e.target as HTMLSelectElement).value))
                }
              >
                {RATE_OPTIONS.map((o) => (
                  <option key={o.value} value={String(o.value)}>
                    {o.label}
                  </option>
                ))}
              </select>
            ) : (
              <span>{localsGroup ? "" : row.stale ? "stale" : "—"}</span>
            )}
          </div>
        );
      })}
    </div>
  );
}
