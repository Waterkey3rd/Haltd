import { describe, expect, it } from "vitest";
import indexHtml from "../index.html?raw";
import rttHtml from "../rtt.html?raw";
import { EN, type I18nKey } from "./locales/en";
import { ZH_CN } from "./locales/zh-CN";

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

  it("covers every data-i18n key referenced in index.html and rtt.html", () => {
    const pages: Array<[string, string]> = [
      ["index.html", indexHtml],
      ["rtt.html", rttHtml],
    ];
    for (const [htmlName, html] of pages) {
      const matches = [
        ...html.matchAll(/data-i18n(?:-(?:title|placeholder|aria-label))?="([^"]+)"/g),
      ];
      expect(matches.length).toBeGreaterThan(10);
      for (const m of matches) {
        const key = m[1] as I18nKey;
        expect(key in EN, `missing EN key "${key}" from ${htmlName}`).toBe(true);
        expect(key in ZH_CN, `missing ZH_CN key "${key}" from ${htmlName}`).toBe(true);
      }
    }
  });
});
