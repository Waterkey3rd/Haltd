import { describe, expect, it } from "vitest";
import indexHtml from "../index.html?raw";
import { getLocale, setLocale, t } from "./i18n";
import { EN, type I18nKey } from "./locales/en";
import { ZH_CN } from "./locales/zh-CN";
import { KEYBOARD_HELP, MOUSE_HELP } from "./timeline/keymap";
import consoleTsx from "./workbench/ConsoleSurface.tsx?raw";

describe("WebUI i18n dictionary integrity", () => {
  it("keeps EN and ZH_CN key sets identical and non-empty", () => {
    const enKeys = Object.keys(EN).sort();
    const zhKeys = Object.keys(ZH_CN).sort();
    expect(zhKeys).toEqual(enKeys);
    for (const key of enKeys as I18nKey[]) {
      expect(EN[key].trim().length).toBeGreaterThan(0);
      expect(ZH_CN[key].trim().length).toBeGreaterThan(0);
    }
  });

  it("covers every data-i18n key in index.html and t() key in ConsoleSurface", () => {
    const htmlMatches = [
      ...indexHtml.matchAll(/data-i18n(?:-(?:title|placeholder|aria-label))?="([^"]+)"/g),
    ];
    expect(htmlMatches.length).toBeGreaterThan(10);
    for (const m of htmlMatches) {
      const key = m[1] as I18nKey;
      expect(key in EN, `missing EN key "${key}" from index.html`).toBe(true);
      expect(key in ZH_CN, `missing ZH_CN key "${key}" from index.html`).toBe(true);
    }

    const consoleMatches = [...consoleTsx.matchAll(/\bt\(\s*"([^"]+)"/g)];
    expect(consoleMatches.length).toBeGreaterThan(10);
    for (const m of consoleMatches) {
      const key = m[1] as I18nKey;
      expect(key in EN, `missing EN key "${key}" from ConsoleSurface.tsx`).toBe(true);
      expect(key in ZH_CN, `missing ZH_CN key "${key}" from ConsoleSurface.tsx`).toBe(true);
    }
  });

  it("translates Timeline help items and dynamic strings when switched to zh-CN", () => {
    const prev = getLocale();
    try {
      setLocale("zh-CN");
      for (const item of [...KEYBOARD_HELP, ...MOUSE_HELP]) {
        expect(t(item.descriptionKey)).toBe(ZH_CN[item.descriptionKey]);
        if (item.keysKey) {
          expect(t(item.keysKey)).toBe(ZH_CN[item.keysKey]);
        }
      }
      expect(t("tl.ctx.zoomFit")).toBe("缩放至全览");
      expect(t("tl.track.autoY")).toBe("自动 Y");
      expect(t("tl.status.disconnected")).toBe("未连接目标板");
    } finally {
      setLocale(prev);
    }
  });
});
