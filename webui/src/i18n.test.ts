import { describe, expect, it } from "vitest";
import { getLocale, setLocale, t } from "./i18n";
import { EN, type I18nKey } from "./locales/en";
import { ZH_CN } from "./locales/zh-CN";
import { KEYBOARD_HELP, MOUSE_HELP } from "./timeline/keymap";
import emptyGuideTsx from "./timeline/ui/EmptyGuide.tsx?raw";
import inspectorDockTsx from "./timeline/ui/InspectorDock.tsx?raw";
import presetsExportTsx from "./timeline/ui/PresetsExportPopovers.tsx?raw";
import statusFooterTsx from "./timeline/ui/StatusFooter.tsx?raw";
import topBarTsx from "./timeline/ui/TopBar.tsx?raw";
import topPopoversTsx from "./timeline/ui/TopPopovers.tsx?raw";
import trackRowTsx from "./timeline/ui/TrackRow.tsx?raw";
import trackWorkspaceTsx from "./timeline/ui/TrackWorkspace.tsx?raw";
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

  it("covers every t() key across Preact Timeline UI components and ConsoleSurface", () => {
    const sources: ReadonlyArray<[string, string]> = [
      ["TopBar.tsx", topBarTsx],
      ["TopPopovers.tsx", topPopoversTsx],
      ["PresetsExportPopovers.tsx", presetsExportTsx],
      ["TrackWorkspace.tsx", trackWorkspaceTsx],
      ["TrackRow.tsx", trackRowTsx],
      ["EmptyGuide.tsx", emptyGuideTsx],
      ["InspectorDock.tsx", inspectorDockTsx],
      ["StatusFooter.tsx", statusFooterTsx],
      ["ConsoleSurface.tsx", consoleTsx],
    ];
    let totalKeys = 0;
    for (const [name, src] of sources) {
      const matches = [...src.matchAll(/\bt\(\s*"([^"]+)"/g)];
      totalKeys += matches.length;
      for (const m of matches) {
        const key = m[1] as I18nKey;
        expect(key in EN, `missing EN key "${key}" from ${name}`).toBe(true);
        expect(key in ZH_CN, `missing ZH_CN key "${key}" from ${name}`).toBe(true);
      }
    }
    expect(totalKeys).toBeGreaterThan(60);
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
