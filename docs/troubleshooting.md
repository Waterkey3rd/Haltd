# 常见问题与故障排查

> **中文** | [English](troubleshooting.en.md)

遇到异常时，先运行下面两条命令收集基线信息，或在 VS Code 命令面板执行 **`Haltd: 收集诊断信息`**（自动脱敏工作区路径并附带 `serve.log` 末尾日志）：

```bash
haltd probe list --json
haltd info --json
```

---

## 1. 找不到探针或驱动库

| 现象 | 原因 | 处理方式 |
|---|---|---|
| 提示找不到 J-Link 动态库 | 未安装 SEGGER J-Link 软件，或使用了绿色版路径 | 仅 J-Link 后端需要此库；安装官方驱动，或在 `.haltd/local.yaml` 设置 `probe.dll`，亦可使用环境变量 `HALTD_DLL` |
| Linux 下 `probe-rs` / `XR-DAP` 报 USB 权限不足 | 缺少 udev 权限规则 | 运行 `haltd probe udev status` 检查并执行 `sudo haltd probe udev install`（SSH/无头主机可加 `--group plugdev` 或 `--mode 0666`），随后重新插拔探针；也可用仓库内 `packaging/udev/69-haltd.rules` / `scripts/install-udev-rules.sh` |
| 探针被占用（退出码 `6`） | 另一个调试器或外部 J-Link 会话持有探针 | 使用默认守护进程转发（不要传 `--no-daemon`），或关闭占用探针的外部程序 |
| XR-DAP 无线 1:1 偶发重启或掉线 | USB 端口供电不足（发射峰值触发欠压）或 SWD 飞线过长振铃 | 改接供电充足的 USB-C / 主板直出接口并适当降低 SWD 速率，详见 [XR-DAP 注意事项](xrdap-notes.md) |

---

## 2. 连不上目标芯片或烧录失败

- **先用离线/基础命令确认配置**：运行 `haltd project --json` 检查 `device`、`elf` 与 `probe` 实际生效来源，或在底部 **Haltd 信息面板** 展开「生效配置覆盖溯源」。
- **SWD 接线与速率**：检查 `SWDIO`、`SWCLK`、`GND` 与 `VTref` 供电；飞线较长时在信息面板将 SWD 速率降至 `1000`–`4000 kHz`。
- **通用探针芯片名匹配**：`probe-rs` 与 `XR-DAP` 要求精确芯片型号或唯一封装名，可通过 `haltd devices --filter STM32H723` 查询准确名称。
- **Windows 路径编码限制**：J-Link DLL 在 Windows 下仅接受系统当前代码页（`CP_ACP`）路径，请避免 ELF 路径包含当前代码页无法表示的字符。

---

## 3. 断点、单步与实时观测异常

- **断点显示灰色未绑定**：确认 ELF 是当前源码编译且带 `-g`，或该源码行在 `-O2` 优化后被合并/消除。
- **`Ctrl+W` 无反应或找不到外层符号**：确认已安装 C/C++ 语言服务（如 `clangd` / C/C++ 扩展）提供符号树，且光标未停留在函数返回值调用链（如 `fn().x`）上。
- **Timeline 无波形数据**：检查顶部采样率不是 `关闭`（`Off`）、目标处于运行态，且表达式为全局或静态变量。
- **信号提示放不下 HSS**：J-Link HSS 通道与字节预算受探针硬件上限限制，可提高 SWD 速率、降低采样率，或选择 `自动（auto）` 模式自动降级为轮询。
- **Peripherals 视图为空**：在信息面板点击 **拉取 SVD** 或运行 `Haltd: 拉取 / 刷新芯片 SVD`；内网受限可配置 `haltd.svd.mirrorPrefix` 或在 `.haltd/project.yaml` 手动指定本地 `svd` 路径。

---

## 4. RTT 无输出或提示不支持

- **非 J-Link 探针（ST-Link / DAPLink / XR-DAP）**：当前版本仅 J-Link 后端实现了原生 RTT（`supports_native_rtt`），其他后端提示不支持属当前阶段预期；通用内存读写 RTT 已列入下一阶段规划。
- **J-Link 下 RTT 无输出**：
  1. 确认固件已调用 `SEGGER_RTT_Init()` 且 ELF 中包含 `_SEGGER_RTT` 符号（可用 `haltd symbols --lookup _SEGGER_RTT` 检查）；
  2. 若链接脚本改变了符号名，在 `.haltd/rtt.yaml` 中显式设置 `controlBlock: 0x2000xxxx`；
  3. 高频二进制通道建议固件侧使用 `SEGGER_RTT_MODE_NO_BLOCK_SKIP` 避免阻塞控制环。
- **终端里无法交互输入命令**：若是固件交互式命令行不回显字符，可在 VS Code 设置中开启 `haltd.rtt.localEcho`。

---

## 5. 收集完整诊断包

在 VS Code 中执行 **`Haltd: 收集诊断信息`**，或在终端查看日志：
- Linux 默认缓存目录：`~/.cache/haltd/serve.log`
- Windows 默认缓存目录：`%LOCALAPPDATA%\haltd\serve.log`
- 可通过 `haltd rpc paths.info` 查看当前守护进程实际使用的路径。
