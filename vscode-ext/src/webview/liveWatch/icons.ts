import { RATE_OPTIONS } from "./formatters";

export function svgChevron(expanded: boolean): SVGSVGElement {
  const svg = document.createElementNS("http://www.w3.org/2000/svg", "svg");
  svg.setAttribute("width", "12");
  svg.setAttribute("height", "12");
  svg.setAttribute("viewBox", "0 0 16 16");
  const path = document.createElementNS("http://www.w3.org/2000/svg", "path");
  path.setAttribute("fill", "currentColor");
  path.setAttribute(
    "d",
    expanded
      ? "M3.2 5.7a.75.75 0 0 1 1.06-.05L8 9.09l3.74-3.44a.75.75 0 1 1 1.02 1.1l-4.25 3.9a.75.75 0 0 1-1.02 0l-4.25-3.9a.75.75 0 0 1-.04-1.05z"
      : "M5.7 3.2a.75.75 0 0 1 1.05.04l3.9 4.25a.75.75 0 0 1 0 1.02l-3.9 4.25a.75.75 0 1 1-1.1-1.02L9.09 8 5.65 4.26A.75.75 0 0 1 5.7 3.2z",
  );
  svg.append(path);
  return svg;
}

export function svgPlus(): SVGSVGElement {
  const svg = document.createElementNS("http://www.w3.org/2000/svg", "svg");
  svg.setAttribute("width", "12");
  svg.setAttribute("height", "12");
  svg.setAttribute("viewBox", "0 0 16 16");
  const path = document.createElementNS("http://www.w3.org/2000/svg", "path");
  path.setAttribute("fill", "currentColor");
  path.setAttribute(
    "d",
    "M8 2.5a.6.6 0 0 1 .6.6v4.3h4.3a.6.6 0 0 1 0 1.2H8.6v4.3a.6.6 0 0 1-1.2 0V8.6H3.1a.6.6 0 0 1 0-1.2h4.3V3.1a.6.6 0 0 1 .6-.6z",
  );
  svg.append(path);
  return svg;
}

export function svgWaveform(): SVGSVGElement {
  const svg = document.createElementNS("http://www.w3.org/2000/svg", "svg");
  svg.setAttribute("width", "12");
  svg.setAttribute("height", "12");
  svg.setAttribute("viewBox", "0 0 16 16");
  const path = document.createElementNS("http://www.w3.org/2000/svg", "path");
  path.setAttribute("fill", "none");
  path.setAttribute("stroke", "currentColor");
  path.setAttribute("stroke-width", "1.4");
  path.setAttribute("stroke-linecap", "round");
  path.setAttribute("stroke-linejoin", "round");
  path.setAttribute("d", "M1.5 9.5H4L6 3.5L9.2 12.5L11.5 7.5H14.5");
  svg.append(path);
  return svg;
}

export function svgMemory(): SVGSVGElement {
  const svg = document.createElementNS("http://www.w3.org/2000/svg", "svg");
  svg.setAttribute("width", "12");
  svg.setAttribute("height", "12");
  svg.setAttribute("viewBox", "0 0 16 16");
  const path = document.createElementNS("http://www.w3.org/2000/svg", "path");
  path.setAttribute("fill", "currentColor");
  path.setAttribute(
    "d",
    "M3.5 3h9A1.5 1.5 0 0 1 14 4.5v7a1.5 1.5 0 0 1-1.5 1.5h-9A1.5 1.5 0 0 1 2 11.5v-7A1.5 1.5 0 0 1 3.5 3zm0 1.2a.3.3 0 0 0-.3.3v7a.3.3 0 0 0 .3.3h9a.3.3 0 0 0 .3-.3v-7a.3.3 0 0 0-.3-.3h-9zM5 6h2v1.4H5V6zm4 0h2v1.4H9V6zm-4 3h2v1.4H5V9zm4 0h2v1.4H9V9z",
  );
  svg.append(path);
  return svg;
}

export function svgCopy(): SVGSVGElement {
  const svg = document.createElementNS("http://www.w3.org/2000/svg", "svg");
  svg.setAttribute("width", "12");
  svg.setAttribute("height", "12");
  svg.setAttribute("viewBox", "0 0 16 16");
  const path = document.createElementNS("http://www.w3.org/2000/svg", "path");
  path.setAttribute("fill", "currentColor");
  path.setAttribute(
    "d",
    "M5 2.5A1.5 1.5 0 0 1 6.5 1h6A1.5 1.5 0 0 1 14 2.5v7A1.5 1.5 0 0 1 12.5 11H11v1.5A1.5 1.5 0 0 1 9.5 14h-6A1.5 1.5 0 0 1 2 12.5v-7A1.5 1.5 0 0 1 3.5 4H5V2.5zm1.2 1.5H9.5A1.5 1.5 0 0 1 11 5.5v4.3h1.5a.3.3 0 0 0 .3-.3v-7a.3.3 0 0 0-.3-.3h-6a.3.3 0 0 0-.3.3V4zM3.5 5.2a.3.3 0 0 0-.3.3v7a.3.3 0 0 0 .3.3h6a.3.3 0 0 0 .3-.3v-7a.3.3 0 0 0-.3-.3h-6z",
  );
  svg.append(path);
  return svg;
}

export const CHEVRON_DOWN_SVG = svgChevron(true);
export const CHEVRON_RIGHT_SVG = svgChevron(false);

export const TOGGLE_BTN_DOWN_TPL = (() => {
  const btn = document.createElement("button");
  btn.type = "button";
  btn.className = "lw-toggle-btn";
  btn.dataset.action = "toggle";
  btn.append(CHEVRON_DOWN_SVG.cloneNode(true));
  return btn;
})();

export const TOGGLE_BTN_RIGHT_TPL = (() => {
  const btn = document.createElement("button");
  btn.type = "button";
  btn.className = "lw-toggle-btn";
  btn.dataset.action = "toggle";
  btn.append(CHEVRON_RIGHT_SVG.cloneNode(true));
  return btn;
})();

export const TOGGLE_SPACER_TPL = (() => {
  const sp = document.createElement("span");
  sp.className = "lw-toggle-spacer";
  return sp;
})();

export const WP_DOT_TPL = (() => {
  const dot = document.createElement("span");
  dot.className = "lw-wp-dot";
  return dot;
})();

export const WAVE_HOVER_TPL = (() => {
  const wrap = document.createElement("span");
  wrap.className = "lw-hover-actions";
  const btn = document.createElement("button");
  btn.type = "button";
  btn.className = "lw-mini-icon-btn";
  btn.dataset.action = "plot";
  btn.title = "Add to Timeline (Ctrl+G)";
  btn.append(svgWaveform());
  wrap.append(btn);
  return wrap;
})();

export const ADDR_HOVER_TPL = (() => {
  const wrap = document.createElement("span");
  wrap.className = "lw-hover-actions";
  const mem = document.createElement("button");
  mem.type = "button";
  mem.className = "lw-mini-icon-btn";
  mem.dataset.action = "memory";
  mem.title = "View in Memory";
  mem.append(svgMemory());
  const copy = document.createElement("button");
  copy.type = "button";
  copy.className = "lw-mini-icon-btn";
  copy.dataset.action = "copy-addr";
  copy.title = "Copy address";
  copy.append(svgCopy());
  wrap.append(mem, copy);
  return wrap;
})();

export const RATE_SELECT_TPL = (() => {
  const sel = document.createElement("select");
  sel.className = "lw-rate-select";
  for (const opt of RATE_OPTIONS) {
    sel.append(new Option(opt.label, String(opt.value)));
  }
  return sel;
})();
