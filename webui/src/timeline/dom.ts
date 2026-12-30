/** Minimal typed DOM helpers shared by Timeline imperative controllers. */

export const byId = <T extends HTMLElement = HTMLElement>(id: string): T | null =>
  document.getElementById(id) as T | null;

type Child = Node | string | null | undefined | false;

export function el<K extends keyof HTMLElementTagNameMap>(
  tag: K,
  props?: Omit<Partial<HTMLElementTagNameMap[K]>, "ariaPressed"> & {
    cls?: string;
    text?: string;
    ariaPressed?: boolean;
  },
  ...children: Child[]
): HTMLElementTagNameMap[K] {
  const node = document.createElement(tag);
  if (props) {
    const { cls, text, ariaPressed, ...rest } = props;
    if (cls) node.className = cls;
    if (text !== undefined) node.textContent = text;
    if (ariaPressed !== undefined) node.setAttribute("aria-pressed", String(ariaPressed));
    Object.assign(node, rest);
  }
  for (const child of children) {
    if (child !== null && child !== undefined && child !== false) node.append(child);
  }
  return node;
}

export function hideIds(...ids: string[]): void {
  for (const id of ids) {
    const node = byId(id);
    if (node) node.hidden = true;
  }
}

export function onOutsideClick(
  popId: string,
  anchorIds: readonly string[],
  onClose: () => void,
): void {
  window.addEventListener("mousedown", (event) => {
    const pop = byId(popId);
    if (!pop || pop.hidden) return;
    const target = event.target as Node | null;
    if (!target || pop.contains(target)) return;
    if (anchorIds.some((id) => byId(id)?.contains(target))) return;
    onClose();
  });
}

export function monoSvg(pathD: string, size = 12): SVGSVGElement {
  const ns = "http://www.w3.org/2000/svg";
  const svg = document.createElementNS(ns, "svg");
  svg.setAttribute("width", String(size));
  svg.setAttribute("height", String(size));
  svg.setAttribute("viewBox", "0 0 16 16");
  svg.setAttribute("aria-hidden", "true");
  const path = document.createElementNS(ns, "path");
  path.setAttribute("fill", "currentColor");
  path.setAttribute("d", pathD);
  svg.append(path);
  return svg;
}
