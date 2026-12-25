### 实时 RTT 终端与信号解码

- **RTT 终端** — 打开原生 VS Code 终端连接任意活跃 RTT 上行通道（支持 ANSI 彩色输出，交互式命令行固件可开启 `haltd.rtt.localEcho` 本地回显）。
- **RTT WebUI** — 多通道缓存日志视图，支持搜索、日志级别/正则过滤、`.log` 导出，并自动解码 `struct:Type` 与 `key=value` 通道用于时间轴绘图。

请确认固件已初始化 SEGGER RTT（ELF 中包含 `_SEGGER_RTT` 符号），或在 `.haltd/rtt.yaml` 中显式指定 `controlBlock`。

[RTT 配置说明](https://github.com/Waterkey3rd/Haltd/blob/main/docs/usage.md)
