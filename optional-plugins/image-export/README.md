# Image Export

Image Export is an optional Haltd WebUI plugin for Timeline and FFT. It runs in the workbench with a read-only chart capture interface. The plugin directory contains the preview, watermark, and encoders.

To install, copy `image-export/` into the workspace’s `.haltd/plugins/` or into Haltd’s user plugin directory. For a workspace installation, open **Plugins and Sources** in Timeline and enable the trusted copy. The same dialog can turn the plugin UI off for the workbench.

- Open **Export image…** from the Timeline menu or command palette, **Export this track…** from a track’s context menu, or **Export image…** in the FFT toolbar.
- A PNG preview is the encoded image that **Save PNG** writes. Use **Refresh preview** to capture the current plot again. The preview can fit the window or show the actual pixel size.
- For GIF, review the layout, click **Record GIF**, and then preview the actual clip before saving. You can keep scrolling or moving the Timeline while recording. Clips run for three or five seconds and can be stopped early.
- The compact footer can include the Haltd mark, a title, and multiple supplementary fields. A local JPEG or PNG can fill the footer or the text and mark. The same crop can also extend behind the chart with a softer treatment. The photo position slider controls the crop.

The plugin requires a Haltd workbench that exposes `capturePlot` and `saveImage`. Standalone browsers download the resulting file. Saving GIF through VS Code also requires the host bridge that advertises GIF support.

## 图片导出

将 `image-export/` 复制到工作区的 `.haltd/plugins/` 或用户插件目录。工作区安装需要在 Timeline 的「插件与数据源」里确认信任。可从这里启用或关闭该插件的界面。

- 在 Timeline 的 `…` 菜单、轨道右键菜单或 FFT 工具栏打开「导出图片」。PNG 保存的是预览里的成品，可刷新预览重新取图。
- GIF 先预览排版，录制后预览成品再保存。录制时可继续操作波形，支持提前结束。
- 水印用紧凑底栏显示所选实验字段。照片可铺满底栏、透过字形显示，也可延伸到图表背景。图表区域的照片处理更淡、更柔和。
