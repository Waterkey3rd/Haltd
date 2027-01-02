const asset = (name) => {
  const url = new URL(name, import.meta.url);
  url.search = new URL(import.meta.url).search;
  return url;
};

const l = (en, zh) => (document.documentElement.lang === "zh-CN" ? zh : en);
const title = () => l("Export image", "导出图片");

export function activate(ctx) {
  let closeDialog;
  let request = 0;
  let disposed = false;
  const open = async (kind, trackName) => {
    if (!ctx.ui.capturePlot || !ctx.ui.saveImage) {
      ctx.ui.setStatusNotice(
        l("Update the Haltd workbench to use Image Export.", "请更新 Haltd 工作台以使用图片导出。"),
      );
      return;
    }
    const id = ++request;
    closeDialog?.();
    try {
      const { openPreview } = await import(asset("./preview.mjs"));
      if (disposed || id !== request) return;
      closeDialog = openPreview(ctx.ui, kind, trackName);
    } catch (error) {
      if (!disposed && id === request) ctx.ui.setStatusNotice(error.message);
    }
  };
  const unregister = ctx.registerExtension({
    id: "actions",
    toolbarActions: [
      { id: "image-export", slot: "more", label: () => title() + "…", run: () => open("timeline") },
      { id: "image-export-fft", slot: "fft", label: () => title() + "…", run: () => open("fft") },
    ],
    commands: [
      {
        id: "image-export-preview",
        group: () => l("Timeline", "波形"),
        label: () => title() + "…",
        keywords: "png gif screenshot snapshot 截图 频谱",
        run: () => open("timeline"),
      },
    ],
    contextMenuItems: [
      {
        id: "image-export-track",
        label: () => l("Export this track…", "导出此轨道…"),
        run: (context) => open("timeline", context.trackName),
      },
    ],
  });
  return () => {
    disposed = true;
    unregister();
    closeDialog?.();
  };
}
