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

function renderMenuEntries(entries: readonly MenuEntry[], onClose: () => void) {
  return entries.map((entry, idx) => {
    if (entry.kind === "sep") {
      return <div key={`sep-${idx}`} class="hl-menu-sep" />;
    }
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

/** Shared lightweight floating context menu for Preact views (Live Watch, Info, Timeline). */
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
      const left = Math.min(props.menu.x, Math.max(4, window.innerWidth - rect.width - 6));
      const top = Math.min(props.menu.y, Math.max(4, window.innerHeight - rect.height - 6));
      el.style.left = `${left}px`;
      el.style.top = `${top}px`;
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

const STANDALONE_TABS = [
  { id: "timeline", href: "/timeline", label: "Timeline" },
  { id: "rtt", href: "/rtt", label: "RTT" },
  { id: "watch", href: "/watch", label: "Live Watch" },
  { id: "info", href: "/info", label: "Info" },
] as const;

/** Shared 4-tab navigation strip for standalone browser mode (/watch, /info). */
export function StandaloneNav(props: { active: "timeline" | "rtt" | "watch" | "info" }) {
  return (
    <nav class="hl-standalone-nav" aria-label="Haltd views">
      {STANDALONE_TABS.map((tab) => (
        <a
          key={tab.id}
          class={`hl-standalone-tab${props.active === tab.id ? " is-active" : ""}`}
          href={tab.href}
          aria-current={props.active === tab.id ? "page" : undefined}
        >
          {tab.label}
        </a>
      ))}
    </nav>
  );
}

/** Shared minimal monochrome SVG icon component (16x16 or 12x12 viewBox). */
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
