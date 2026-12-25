### 选择调试探针

Haltd 通过单一常驻守护进程统一支持三类调试探针后端：

- **J-Link** — 安装 SEGGER J-Link Software 后即可使用（支持 1 kHz HSS、原生 RTT、FlashBP 及与 Ozone 共存）。
- **ST-Link / DAPLink / CMSIS-DAP** — 内置 `probe-rs` 支持，无需额外驱动（Linux 下请确保已配置 udev USB 权限）。
- **XR-DAP** — 支持 USB 有线、1:1 无线以及手动触发的局域网发现。

运行 **选择调试探针** 可检测已连接的探针，并将本机选择写入 `.haltd/local.yaml`，不会修改团队共享配置。

[快速上手文档](https://github.com/Waterkey3rd/Haltd/blob/main/docs/quickstart.md)
