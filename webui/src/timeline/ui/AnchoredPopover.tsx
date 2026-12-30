/**
 * Shared accessible Popover and Modal Backdrop primitives for the Timeline UI.
 */

import type { ComponentChildren } from "preact";
import { useEffect, useRef } from "preact/hooks";
import { t } from "../../i18n";
import { KitIcon } from "../../kit/ui";

export const CLOSE_ICON_PATH = "M4.2 4.2l7.6 7.6M11.8 4.2l-7.6 7.6";

export function AnchoredPopover(props: {
  id: string;
  className: string;
  anchorId: string;
  alignRight?: boolean;
  bottomAnchor?: boolean;
  title: string;
  onClose: () => void;
  children: ComponentChildren;
}) {
  const ref = useRef<HTMLDivElement>(null);

  useEffect(() => {
    const position = () => {
      const pop = ref.current;
      const anchor = document.getElementById(props.anchorId);
      if (!pop || !anchor) return;
      const rect = anchor.getBoundingClientRect();
      if (props.bottomAnchor) {
        pop.style.top = "auto";
        pop.style.bottom = `${Math.max(32, window.innerHeight - rect.top + 6)}px`;
        pop.style.left = "auto";
        pop.style.right = `${Math.max(8, Math.round(window.innerWidth - rect.right))}px`;
      } else {
        pop.style.bottom = "auto";
        pop.style.top = `${Math.round(rect.bottom + 6)}px`;
        if (props.alignRight) {
          pop.style.left = "auto";
          pop.style.right = `${Math.max(8, Math.round(window.innerWidth - rect.right))}px`;
        } else {
          pop.style.right = "auto";
          pop.style.left = `${Math.max(8, Math.min(rect.left, window.innerWidth - 348))}px`;
        }
      }
    };
    position();
    const onDown = (e: MouseEvent) => {
      const target = e.target as Node | null;
      const anchor = document.getElementById(props.anchorId);
      if (!target || ref.current?.contains(target) || anchor?.contains(target)) return;
      props.onClose();
    };
    window.addEventListener("resize", position);
    document.addEventListener("mousedown", onDown);
    return () => {
      window.removeEventListener("resize", position);
      document.removeEventListener("mousedown", onDown);
    };
  }, [props.anchorId, props.alignRight, props.bottomAnchor, props.onClose]);

  return (
    <div ref={ref} id={props.id} class={`popover ${props.className}`}>
      <div class="popover-header">
        <span>{props.title}</span>
        <button
          type="button"
          class="mini-btn icon-only-mini"
          title={t("common.close")}
          aria-label={t("common.close")}
          onClick={props.onClose}
        >
          <KitIcon path={CLOSE_ICON_PATH} size={13} class="icon" strokeWidth={1.5} />
        </button>
      </div>
      {props.children}
    </div>
  );
}

export function ModalBackdrop(props: {
  id?: string;
  onClose: () => void;
  children: ComponentChildren;
}) {
  const backdropRef = useRef<HTMLDivElement>(null);
  useEffect(() => {
    const onDown = (e: MouseEvent) => {
      if (e.target === backdropRef.current) props.onClose();
    };
    window.addEventListener("mousedown", onDown);
    return () => window.removeEventListener("mousedown", onDown);
  }, [props.onClose]);

  return (
    <div ref={backdropRef} id={props.id} class="modal-backdrop">
      {props.children}
    </div>
  );
}
