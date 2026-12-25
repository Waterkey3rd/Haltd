/** Crisp monochrome 16x16 vector icons matching Haltd's instrument aesthetic. */

const svg = (body: string, cls = "hi-icon", size = 14): string =>
  `<svg class="${cls}" width="${size}" height="${size}" viewBox="0 0 16 16" fill="none" stroke="currentColor" stroke-width="1.35" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true">${body}</svg>`;

export const ICONS = {
  refresh: () => svg(`<path d="M13.2 8a5.2 5.2 0 1 1-1.4-3.5"/><path d="M13.5 2.5v3h-3"/>`),
  lan: () =>
    svg(
      `<rect x="2" y="2.5" width="4.5" height="3.5" rx="0.6"/><rect x="9.5" y="2.5" width="4.5" height="3.5" rx="0.6"/><rect x="5.75" y="10" width="4.5" height="3.5" rx="0.6"/><path d="M4.25 6v2h7.5V6M8 8v2"/>`,
    ),
  sliders: () =>
    svg(
      `<path d="M2.5 4h11M2.5 8h11M2.5 12h11"/><circle cx="5.5" cy="4" r="1.4" fill="var(--vscode-editor-background)"/><circle cx="10.5" cy="8" r="1.4" fill="var(--vscode-editor-background)"/><circle cx="6.5" cy="12" r="1.4" fill="var(--vscode-editor-background)"/>`,
    ),
  fileCode: () =>
    svg(
      `<path d="M4 2h5.5L13 5.5V14H4a1 1 0 0 1-1-1V3a1 1 0 0 1 1-1Z"/><path d="M9.5 2v3.5H13"/><path d="M6.4 8.5 5 10l1.4 1.5M9.6 8.5 11 10l-1.4 1.5"/>`,
    ),
  chip: () =>
    svg(
      `<rect x="4.5" y="4.5" width="7" height="7" rx="0.8"/><path d="M6.5 2v2.5M9.5 2v2.5M6.5 11.5V14M9.5 11.5V14M2 6.5h2.5M2 9.5h2.5M11.5 6.5H14M11.5 9.5H14"/>`,
    ),
  plus: () => svg(`<path d="M8 3.2v9.6M3.2 8h9.6"/>`),
  close: () => svg(`<path d="M4.2 4.2l7.6 7.6M11.8 4.2l-7.6 7.6"/>`, "hi-icon", 12),
  chevronRight: () => svg(`<path d="M6 3.8 10.2 8 6 12.2"/>`, "hi-icon hi-chevron", 12),
  chevronDown: () => svg(`<path d="M3.8 6 8 10.2 12.2 6"/>`, "hi-icon", 12),
  download: () => svg(`<path d="M8 2.5v7.5M5.2 7.5 8 10.3l2.8-2.8M3 13h10"/>`),
  search: () => svg(`<circle cx="7" cy="7" r="4.2"/><path d="M10.2 10.2 13.5 13.5"/>`),
  eye: () =>
    svg(
      `<path d="M1.8 8C3.3 5.2 5.4 4 8 4s4.7 1.2 6.2 4c-1.5 2.8-3.6 4-6.2 4s-4.7-1.2-6.2-4Z"/><circle cx="8" cy="8" r="1.7"/>`,
    ),
  goToFile: () => svg(`<path d="M6 3H3v10h10v-3"/><path d="M8.5 7.5 13 3M9.5 3H13v3.5"/>`),
  copy: () =>
    svg(
      `<rect x="5.5" y="5.5" width="7.5" height="8" rx="0.8"/><path d="M10.5 5.5V3.5a.8.8 0 0 0-.8-.8H3.8a.8.8 0 0 0-.8.8v6.2a.8.8 0 0 0 .8.8h1.7"/>`,
    ),
  terminal: () =>
    svg(
      `<rect x="2" y="3" width="12" height="10" rx="1"/><path d="M4.8 6.5 7 8.3 4.8 10.1M8.2 10.2h3"/>`,
    ),
  check: () => svg(`<path d="M3.2 8.4 6.4 11.4 12.8 4.8"/>`, "hi-icon", 12),
  build: () => svg(`<path d="M3.5 12.5 9.2 6.8M7.5 3.2l5.3 5.3-1.8 1.8-5.3-5.3 1.8-1.8Z"/>`),
  dot: (filled: boolean) =>
    `<svg class="hi-dot" width="8" height="8" viewBox="0 0 8 8" aria-hidden="true">${
      filled
        ? `<circle cx="4" cy="4" r="3.2" fill="currentColor"/>`
        : `<circle cx="4" cy="4" r="2.7" fill="none" stroke="currentColor" stroke-width="1.3"/>`
    }</svg>`,
};
