# Haltd 5 分钟快速上手

> **中文** | [English](quickstart.en.md)

本指南帮你按手头的探针类型，在 5 分钟内跑通「安装 → 配置工程 → 查看信息面板 → F5 调试并看到实时变量」。全量配置与高级玩法请见 [用户使用手册](usage.md)。

---

## 第 1 步：安装与探针准备

在 VS Code（≥ 1.90）中安装对应平台的 `haltd-*.vsix`（已内置 `haltd` 后端二进制）。按你使用的探针选择其中一条路径：

### 路径 A：J-Link
1. 安装官方 **SEGGER J-Link 驱动软件包**（Linux 默认 `/opt/SEGGER/JLink`，Windows 默认 `C:\Program Files\SEGGER\JLink`）。
2. 如使用绿色版或自定义路径，稍后在 `.haltd/local.yaml` 中设置 `probe.dll` 或通过环境变量 `HALTD_DLL` 指定。
3. 能力特点：1 kHz HSS 高速采样、原生 RTT、Flash 断点、与 Ozone 并连。

### 路径 B：ST-Link / DAPLink / CMSIS-DAP v2（`probe-rs` 内置，免 J-Link DLL）
1. **无需安装 J-Link 软件**。
2. Linux 用户执行 `sudo haltd probe udev install` 一键注册 USB udev 权限规则（覆盖 XR-DAP、CMSIS-DAP v2 与 ST-Link，然后重插探针）；Windows 使用内置 WinUSB 驱动即可。
3. 可通过 `haltd probe list` 确认探针已被识别。

### 路径 C：XR-DAP-S3（有线 / 1:1 无线）
1. **无需安装 J-Link 软件**。
2. 接好 USB 数据线（Linux 首次使用请先执行 `sudo haltd probe udev install`；无线 1:1 发射端建议使用供电充足的 USB 端口，详见 [XR-DAP 注意事项](xrdap-notes.md)）。
3. 局域网 Wi-Fi TCP 模式（Preview）可通过面板探针栏的 **LAN 扫描图标** 或 `haltd probe list --lan` 发现。

---

## 第 2 步：一键配置工程

1. 确认固件编译时带 `-g` 调试信息（完全兼容 `-O2` 优化）。
2. 打开固件工程目录，在命令面板（`Ctrl+Shift+P`）运行 **`Haltd: 一键配置工程`**（`Haltd: Configure Project`），或通过首次激活提示打开 **Haltd 快速上手（Walkthrough）**。
3. 确认自动识别出的目标芯片型号与 `.elf` 路径后，Haltd 会生成：
   - `.haltd/project.yaml`：团队共享的芯片、ELF、速率与停机保护配置（推荐提交 Git）；
   - `.haltd/local.yaml`：个人探针序列号 / DLL 覆盖（自动写入 `.haltd/.gitignore`）；
   - `.vscode/launch.json`：极简 `Haltd: Build & Debug` 与 `Haltd: Attach` 入口。

---

## 第 3 步：在 Haltd 信息面板核对硬件与内存（无需接板子）

点击左侧活动栏的 **Haltd** 图标打开信息侧边栏（也可运行 `Haltd: 打开工程与内存信息`）：

1. **选探针**：探针下拉栏自动列出当前在线的 USB 探针，右侧点击刷新图标可重扫，点击局域网图标可按需扫描 XR-DAP，选中即刻写入 `.haltd/local.yaml`。
2. **核对内存用量**：右侧进度条直接展示 `FLASH`、`DTCM`、`AXI-SRAM` 等存储区占用；点击任意存储区进入 **内存 Map** 视图，可按源文件 Treemap 下钻。
3. **电机/电源板安全检查**：在 **停机冻结外设** 旁点击「选择外设」，按需勾选 `iwdg*`、`tim1`、`tim8` 等外设，确保断点停机时自动冻结看门狗与 PWM。

---

## 第 4 步：F5 开始调试与不停机观测

1. 接好探针与目标板，按 **`F5`** 自动增量烧录变化扇区并停在 `main`（或选择 **Haltd: Attach** 不复位附着运行中的目标板）。
2. 观察变量：
   - 光标放在 C/C++ 源码中的任意变量或成员表达式上，按 **`Ctrl+W`**（macOS `Cmd+W`）直接加入 **实时监视（Live Watch）**；
   - 按 **`Ctrl+G`**（macOS `Cmd+G`）直接加入 **时间轴示波器（Timeline）**；
   - 修改代码后按 **`F6`** 执行 **Build & Reload**，仅擦写变更扇区并保持监视与断点不丢失。
3. 查看 RTT：运行 **`Haltd: 打开 RTT 终端`** 选择任意上行通道，或运行 **`Haltd: 打开 RTT 面板`** 在 WebUI 中使用多通道缓存与过滤。

---

## 下一步阅读

- [Haltd 信息面板说明](info-panel.md)
- [WebUI（时间轴与 RTT 面板）导览](webui.md)
- [常见问题与排障](troubleshooting.md)
- [全量用户手册与自定义参考](usage.md)
