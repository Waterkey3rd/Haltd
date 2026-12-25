import { EN, type I18nKey } from "./locales/en";
import { ZH_CN } from "./locales/zh-CN";

export type Locale = "en" | "zh-CN";

const STORAGE_KEY = "haltd.lang";
const DICTS: Record<Locale, Record<I18nKey, string>> = {
  en: EN,
  "zh-CN": ZH_CN,
};

function normalizeLocale(raw: string | null | undefined): Locale | null {
  if (!raw) return null;
  const lower = raw.trim().toLowerCase();
  if (lower.startsWith("zh")) return "zh-CN";
  if (lower.startsWith("en")) return "en";
  return null;
}

function detectInitialLocale(): Locale {
  if (typeof window === "undefined") return "en";
  const urlLang = normalizeLocale(new URLSearchParams(window.location.search).get("lang"));
  if (urlLang) return urlLang;
  try {
    const saved = normalizeLocale(window.localStorage.getItem(STORAGE_KEY));
    if (saved) return saved;
  } catch {
    // Ignore storage access errors in restricted webviews.
  }
  return normalizeLocale(navigator.language) ?? "en";
}

let currentLocale: Locale = detectInitialLocale();
const listeners = new Set<(locale: Locale) => void>();

export function getLocale(): Locale {
  return currentLocale;
}

export function setLocale(next: Locale): void {
  if (currentLocale === next) return;
  currentLocale = next;
  if (typeof window !== "undefined") {
    try {
      window.localStorage.setItem(STORAGE_KEY, next);
    } catch {
      // Ignore storage errors.
    }
  }
  applyI18n();
  for (const cb of listeners) cb(next);
}

export function toggleLocale(): Locale {
  const next: Locale = currentLocale === "zh-CN" ? "en" : "zh-CN";
  setLocale(next);
  return next;
}

export function onLocaleChange(cb: (locale: Locale) => void): () => void {
  listeners.add(cb);
  return () => listeners.delete(cb);
}

export function t(key: I18nKey, vars?: Record<string, string | number>): string {
  const dict = DICTS[currentLocale] ?? EN;
  let text = dict[key] ?? EN[key] ?? key;
  if (vars) {
    for (const [k, v] of Object.entries(vars)) {
      text = text.replaceAll(`{${k}}`, String(v));
    }
  }
  return text;
}

export function applyI18n(root?: ParentNode): void {
  if (typeof document === "undefined") return;
  const target = root ?? document;
  document.documentElement.lang = currentLocale;
  const titleEl = document.querySelector<HTMLElement>("title[data-i18n]");
  if (titleEl?.dataset.i18n) {
    document.title = t(titleEl.dataset.i18n as I18nKey);
  }
  for (const el of target.querySelectorAll<HTMLElement>("[data-i18n]")) {
    const key = el.dataset.i18n as I18nKey | undefined;
    if (key) el.textContent = t(key);
  }
  for (const el of target.querySelectorAll<HTMLElement>("[data-i18n-title]")) {
    const key = el.dataset.i18nTitle as I18nKey | undefined;
    if (key) {
      const value = t(key);
      el.title = value;
      if (el.tagName === "BUTTON" && !el.textContent?.trim()) {
        el.setAttribute("aria-label", value);
      }
    }
  }
  for (const el of target.querySelectorAll<HTMLInputElement>("[data-i18n-placeholder]")) {
    const key = el.dataset.i18nPlaceholder as I18nKey | undefined;
    if (key) el.placeholder = t(key);
  }
  for (const el of target.querySelectorAll<HTMLElement>("[data-i18n-aria-label]")) {
    const key = el.dataset.i18nAriaLabel as I18nKey | undefined;
    if (key) el.setAttribute("aria-label", t(key));
  }
  for (const btn of target.querySelectorAll<HTMLElement>("[data-lang-toggle]")) {
    btn.textContent = currentLocale === "zh-CN" ? "EN" : "中文";
  }
  syncNavLinks(target);
}

/** Preserve theme, lang, and workspace query parameters across /timeline <-> /rtt links. */
export function syncNavLinks(root: ParentNode = document): void {
  if (typeof window === "undefined") return;
  const cur = new URLSearchParams(window.location.search);
  const qs = new URLSearchParams();
  const theme = cur.get("theme") ?? document.documentElement.dataset.theme;
  if (theme) qs.set("theme", theme);
  qs.set("lang", currentLocale);
  const workspace = cur.get("workspace");
  if (workspace) qs.set("workspace", workspace);
  const suffix = `?${qs.toString()}`;
  for (const a of root.querySelectorAll<HTMLAnchorElement>(
    'a[href^="/timeline"], a[href^="/rtt"]',
  )) {
    const base = a.getAttribute("href")?.split("?")[0];
    if (base === "/timeline" || base === "/rtt") {
      a.setAttribute("href", `${base}${suffix}`);
    }
  }
}

export function wireLangToggles(root: ParentNode = document): void {
  applyI18n(root);
  for (const btn of root.querySelectorAll<HTMLElement>("[data-lang-toggle]")) {
    btn.addEventListener("click", () => {
      toggleLocale();
    });
  }
}
