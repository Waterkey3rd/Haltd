### F5 调试、实时监视与时间轴

按 **F5** 仅烧录变更扇区并停在 `main`，或选择 **Haltd: Attach** 在不复位的情况下附着运行中的目标板。

- **Live Watch** — 不停机实时观测全局变量、结构体及 C++ 容器（`std::array`、`Eigen`、`etl`）。将光标放在任意符号上按 `Ctrl+W`（macOS 为 `Cmd+W`）即可添加。
- **Timeline（时间轴）** — 以示波器视图流式绘制 1 kHz HSS 或轮询波形（光标处按 `Ctrl+G` 添加信号，按 `Ctrl+Shift+T` 打开面板）。
- **构建并重载** — 按 `F6` 增量编译、仅烧录变更扇区并保留当前监视项。

[WebUI 与时间轴指南](https://github.com/Waterkey3rd/Haltd/blob/main/docs/webui.md)
