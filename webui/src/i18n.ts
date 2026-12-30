import { EN, type I18nKey } from "./locales/en";
import { ZH_CN } from "./locales/zh-CN";

export type Locale = "en" | "zh-CN";

const STORAGE_KEY = "haltd.lang";
const DICTS: Record<Locale, Record<I18nKey, string>> = { en: EN, "zh-CN": ZH_CN };

const normLocale = (raw: string | null | undefined): Locale | null => {
  const s = raw?.trim().toLowerCase();
  return s?.startsWith("zh") ? "zh-CN" : s?.startsWith("en") ? "en" : null;
};

function detectInitialLocale(): Locale {
  if (typeof window === "undefined") return "en";
  const url = normLocale(new URLSearchParams(window.location.search).get("lang"));
  if (url) return url;
  try {
    const saved = normLocale(window.localStorage.getItem(STORAGE_KEY));
    if (saved) return saved;
  } catch {}
  return normLocale(navigator.language) ?? "en";
}

let currentLocale: Locale = detectInitialLocale();
const listeners = new Set<(locale: Locale) => void>();

export const getLocale = (): Locale => currentLocale;

export function setLocale(next: Locale): void {
  if (currentLocale === next) return;
  currentLocale = next;
  if (typeof window !== "undefined") {
    try {
      window.localStorage.setItem(STORAGE_KEY, next);
    } catch {}
    if (typeof document !== "undefined") document.documentElement.lang = next;
  }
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
  let text = (DICTS[currentLocale] ?? EN)[key] ?? EN[key] ?? key;
  if (vars) {
    for (const [k, v] of Object.entries(vars)) text = text.replaceAll(`{${k}}`, String(v));
  }
  return text;
}
