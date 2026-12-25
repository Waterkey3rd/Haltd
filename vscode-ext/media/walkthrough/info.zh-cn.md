### 查看芯片、配置与内存 Map

随时点击左侧活动栏的 **Haltd** 图标（或运行 **`Haltd: 打开工程与内存信息`**），无需启动调试会话或连接探针即可使用：

- **即时切换** — 直接选择调试探针（支持一键 USB / 局域网刷新）、目标 MCU、ELF 产物、SWD 速率、烧录策略与调试开关，无需填表保存。
- **停机外设冻结** — 从可筛选的外设符号表中勾选定时器与看门狗（如 `tim1`、`iwdg1`），断点停机时自动冻结 PWM 与看门狗硬件。
- **Memory Map** — 查看 FLASH / DTCM / AXI-SRAM 分区占用及与上次构建的增减变化，支持按文件下钻 Treemap、跳转源码或将全局变量加入 Live Watch。

[信息面板使用指南](https://github.com/Waterkey3rd/Haltd/blob/main/docs/info-panel.md)
