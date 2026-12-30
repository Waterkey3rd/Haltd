import type { ComponentChildren, RefObject } from "preact";
import { useEffect, useRef } from "preact/hooks";

export type MenuEntry =
  | { readonly kind: "sep" }
  | {
      readonly kind: "item";
      readonly label: string;
      readonly shortcut?: string;
      readonly disabled?: boolean;
      readonly onClick: () => void;
    }
  | {
      readonly kind: "submenu";
      readonly label: string;
      readonly items: readonly MenuEntry[];
    };

export interface FloatingMenuState {
  readonly x: number;
  readonly y: number;
  readonly items: readonly MenuEntry[];
}

export const KIT_ICONS = {
  refresh: "M13 8a5 5 0 1 1-1.35-3.4M13.2 2.6v2.9h-2.9",
  sliders: "M3 4h10M3 8h10M3 12h10M6 2.5v3M10 6.5v3M7 10.5v3",
  fileCode: "M4 2h5.5L13 5.5V14H4V2zM9 2v4h4",
  lan: "M2.5 11.5h11M8 8.5v3M4.5 4h7v4.5h-7z",
  chip: "M5 5h6v6H5zM7 2v3M9 2v3M7 11v3M9 11v3M2 7h3M2 9h3M11 7h3M11 9h3",
  chevronDown: "M4 6l4 4 4-4",
  chevronUp: "M4 10l4-4 4 4",
  chevronRight: "M6 4l4 4-4 4",
  build: "M3 13l4-4M10.5 3.5l2 2-5.5 5.5-2-2z",
  plus: "M8 3.5v9M3.5 8h9",
  close: "M4.5 4.5l7 7M11.5 4.5l-7 7",
  check: "M3.5 8.5l3 3 6-6.5",
  search: "M7 2.5a4.5 4.5 0 1 0 0 9 4.5 4.5 0 0 0 0-9zM10.5 10.5L13.5 13.5",
  download: "M8 2.5v7.5M5 7l3 3 3-3M3 12.5h10",
  terminal: "M3 4.5l3.5 3.5L3 11.5M8 11.5h5",
  copy: "M5.5 5.5h7v8h-7zM3.5 10.5h-1v-8h7v1",
  eye: "M2 8s2.5-4 6-4 6 4 6 4-2.5 4-6 4-6-4-6-4zM8 6.5a1.5 1.5 0 1 0 0 3 1.5 1.5 0 0 0 0-3z",
  trash: "M3 4.5h10M6 4.5V3h4v1.5M4.5 4.5l.6 8.5h5.8l.6-8.5",
  pause: "M5 3.5h2v9H5zM9 3.5h2v9H9z",
  play: "M4.5 3.5 12.5 8l-8 4.5z",
} as const;

export function useClickOutside(
  open: boolean,
  refs: readonly RefObject<HTMLElement | null>[],
  onClose: () => void,
): void {
  useEffect(() => {
    if (!open) return;
    const onDown = (e: MouseEvent) => {
      const t = e.target as Node | null;
      if (!refs.some((r) => r.current?.contains(t))) onClose();
    };
    const onKey = (e: KeyboardEvent) => {
      if (e.key === "Escape") onClose();
    };
    document.addEventListener("mousedown", onDown);
    window.addEventListener("keydown", onKey);
    return () => {
      document.removeEventListener("mousedown", onDown);
      window.removeEventListener("keydown", onKey);
    };
  }, [open, onClose, refs]);
}

function renderMenuEntries(entries: readonly MenuEntry[], onClose: () => void) {
  return entries.map((entry, idx) => {
    if (entry.kind === "sep") return <div key={`sep-${idx}`} class="hl-menu-sep" />;
    if (entry.kind === "submenu") {
      return (
        <div key={`sub-${entry.label}-${idx}`} class="hl-menu-item hl-menu-sub-trigger">
          <span>{entry.label}</span>
          <span class="hl-menu-shortcut">▸</span>
          <div class="hl-menu-sub">{renderMenuEntries(entry.items, onClose)}</div>
        </div>
      );
    }
    return (
      <button
        key={`${entry.label}-${idx}`}
        type="button"
        class="hl-menu-item"
        disabled={entry.disabled}
        onClick={() => {
          onClose();
          entry.onClick();
        }}
      >
        <span>{entry.label}</span>
        {entry.shortcut ? <span class="hl-menu-shortcut">{entry.shortcut}</span> : null}
      </button>
    );
  });
}

/** Shared lightweight floating context menu for Preact views. */
export function FloatingMenu(props: {
  menu: FloatingMenuState | null;
  onClose: () => void;
  className?: string;
}) {
  const ref = useRef<HTMLDivElement>(null);
  useEffect(() => {
    if (!props.menu) return;
    const el = ref.current;
    if (el) {
      const rect = el.getBoundingClientRect();
      el.style.left = `${Math.min(props.menu.x, Math.max(4, window.innerWidth - rect.width - 6))}px`;
      el.style.top = `${Math.min(props.menu.y, Math.max(4, window.innerHeight - rect.height - 6))}px`;
    }
    const onDown = (e: MouseEvent) => {
      if (ref.current && e.target instanceof Node && !ref.current.contains(e.target)) {
        props.onClose();
      }
    };
    const onKey = (e: KeyboardEvent) => {
      if (e.key === "Escape") props.onClose();
    };
    window.addEventListener("mousedown", onDown);
    window.addEventListener("keydown", onKey);
    window.addEventListener("resize", props.onClose);
    window.addEventListener("blur", props.onClose);
    return () => {
      window.removeEventListener("mousedown", onDown);
      window.removeEventListener("keydown", onKey);
      window.removeEventListener("resize", props.onClose);
      window.removeEventListener("blur", props.onClose);
    };
  }, [props.menu, props.onClose]);
  if (!props.menu) return null;
  return (
    <div
      ref={ref}
      class={props.className ?? "hl-menu"}
      role="menu"
      style={{ left: `${props.menu.x}px`, top: `${props.menu.y}px` }}
    >
      {renderMenuEntries(props.menu.items, props.onClose)}
    </div>
  );
}

/** Shared minimal monochrome SVG icon component (16x16 viewBox). */
export function KitIcon(props: {
  path: string;
  size?: number;
  viewBox?: string;
  class?: string;
  strokeWidth?: number;
}) {
  const size = props.size ?? 14;
  return (
    <svg
      width={size}
      height={size}
      viewBox={props.viewBox ?? "0 0 16 16"}
      fill="none"
      stroke="currentColor"
      stroke-width={props.strokeWidth ?? 1.4}
      stroke-linecap="round"
      stroke-linejoin="round"
      class={props.class ? `kit-icon ${props.class}` : "kit-icon"}
      aria-hidden="true"
    >
      <path d={props.path} />
    </svg>
  );
}

export function Tabs<T extends string>(props: {
  items: ReadonlyArray<readonly [T, string]>;
  active: T;
  onSelect: (id: T) => void;
  class?: string;
}) {
  return (
    <div class={props.class ? `ui-tabs ${props.class}` : "ui-tabs"}>
      {props.items.map(([id, label]) => (
        <button
          key={id}
          type="button"
          class={`ui-tab${props.active === id ? " is-active" : ""}`}
          onClick={() => props.onSelect(id)}
        >
          {label}
        </button>
      ))}
    </div>
  );
}

export function Segmented<T extends string>(props: {
  options: ReadonlyArray<readonly [T, string]>;
  value: T;
  onChange: (value: T) => void;
  class?: string;
}) {
  return (
    <div class={props.class ? `ui-seg ${props.class}` : "ui-seg"}>
      {props.options.map(([val, label]) => (
        <button
          key={val}
          type="button"
          class={props.value === val ? "is-active" : undefined}
          onClick={() => props.onChange(val)}
        >
          {label}
        </button>
      ))}
    </div>
  );
}

export function IconBtn(props: {
  icon: string;
  title: string;
  size?: number;
  active?: boolean;
  class?: string;
  onClick: () => void;
}) {
  return (
    <button
      type="button"
      class={`ui-icon-btn${props.active ? " is-active" : ""}${props.class ? ` ${props.class}` : ""}`}
      title={props.title}
      aria-label={props.title}
      onClick={props.onClick}
    >
      <KitIcon path={props.icon} size={props.size ?? 14} />
    </button>
  );
}

export interface TableCol {
  readonly label?: string;
  readonly class?: string;
  readonly width?: string;
}

export function SimpleTable(props: {
  cols: readonly TableCol[];
  rows: ComponentChildren;
  class?: string;
}) {
  return (
    <table class={props.class ? `ui-table ${props.class}` : "ui-table"}>
      <thead>
        <tr>
          {props.cols.map((c, i) => (
            <th key={c.label ?? i} class={c.class} style={c.width ? { width: c.width } : undefined}>
              {c.label}
            </th>
          ))}
        </tr>
      </thead>
      <tbody>{props.rows}</tbody>
    </table>
  );
}

export function Disclosure(props: {
  title: string;
  meta?: string;
  defaultOpen?: boolean;
  children: ComponentChildren;
}) {
  return (
    <details class="ui-details" open={props.defaultOpen}>
      <summary>
        <KitIcon path={KIT_ICONS.chevronRight} size={12} class="ui-chev" />
        <span style="flex:1;min-width:0">{props.title}</span>
        {props.meta && <span class="muted mono">{props.meta}</span>}
      </summary>
      <div class="ui-details-body">{props.children}</div>
    </details>
  );
}
