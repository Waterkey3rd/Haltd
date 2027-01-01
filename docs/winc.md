# Winc 嵌入式开发方案 · Haltd + CMake + clangd

以 Winc 0.4.0 为基线。插件 0.2.0 包含[调试器和命令清单](examples/winc/haltd/plugin.json)、[按需执行的脚本](examples/winc/haltd/add.mjs)，配合工程里的[运行配置](examples/winc/run.json)。清单和运行配置已通过该版本的 `Plugin::parse` 和 `parse_run_configs`。在 Linux 的 `screen` 工程上，已用 J-Link 和 STM32F103C8T6 验证 Attach，并确认 Winc 可以将表达式添加到 Live Watch 和 Timeline。下面的第二阶段是设计提案。

## 日常操作

| 在 Winc 里做什么 | 预期行为 |
| --- | --- |
| 打开工程，首次运行 **CMake · Configure Debug** | CMake 按 preset 生成构建目录和编译数据库。clangd 据此提供跳转、补全与诊断 |
| 运行 **CMake · Build Debug** | 在内置终端增量编译，不连接探针 |
| 选择 **Haltd · Attach** | 用已有 ELF 加载符号，观察当前运行或暂停状态。跳过构建、烧写和复位 |
| 选择 **Haltd · Debug** | 保存后构建，退出码为 0 才启动 `haltd dap`。由 Haltd 按工程策略下载、复位并运行到 main |
| 断点、单步、查看调用栈和局部变量 | 留在 Winc 原生调试面板，沿用当前键位方案 |
| 观察运行中的变量、写 RTT、调参、读 SVD | 调试启动后自动打开已配对的 WebUI，在同一个标签页分屏使用 |
| Ctrl+Alt+G | 将选区或光标所在表达式加到 Timeline，同步活动预设 |
| Ctrl+Alt+W | 将表达式加到 Live Watch，已有行直接定位 |
| Restart | Winc 断开后重走选中的配置。Debug 会再构建，Attach 仍跳过构建。新会话使用新链接 |

保留 Winc 的命令面板、运行配置选择和快捷键。Linux/Windows 的 VS Code 键位用 F5 启动、F9 切断点、F6 暂停、Ctrl+Shift+F5 重启。JetBrains 键位用 Shift+F9 启动、Ctrl+F8 切断点。插件不绑定 F6，也不接管普通桌面程序的 LLDB 调试。参见 [Winc 键位表](https://github.com/DEEIX-AI/Winc/blob/v0.4.0/crates/winc-keymap/src/presets.rs)与[调试启动流程](https://github.com/DEEIX-AI/Winc/blob/v0.4.0/crates/winc-app/src/app/debug.rs)。

### Winc 和 VS Code 同时使用

两个编辑器默认共享 47210 / 47211。Winc 用 PATH 中的 `haltd dap`，VS Code 默认优先使用 VSIX 内置的 CLI。同为 0.10.2 的两个构建也可能包含不同功能。建议使用同一包中的 CLI 和 VSIX，或在 VS Code 中把 `haltd.path` 设为 Winc 使用的 CLI 的绝对路径。

升级后如果遇到 `versionIncompatible`，先确认没有调试或录波任务。旧版 VS Code 窗口和 WebUI 即使没有调试也可能保持连接。关闭旧页面并重载相关 VS Code 窗口，等旧 daemon 空闲退出后再启动 Winc。用 `haltd serve --ensure --json` 查看实际的 `identity.buildId` 和 PID。无需手动杀进程。

## 从编辑器发送表达式

在本地 C/C++ 文件中，把光标停在 `motor.speed` 的 `speed` 上，或选中 `adc[0]`，按上表的快捷键。右键也可以选择 **Haltd: Add to Timeline** 或 **Haltd: Add to Live Watch**。有选区时优先使用选区。表达式须能由当前 ELF 和目标解析。Winc 不提供 VS Code 的文档符号作用域推断，在 C++ 中可直接选择带命名空间的完整表达式。

Winc 0.4.0 的快捷键条件没有调试状态。新键只绑定本地 C/C++，保留 Ctrl+G 跳转行和 Ctrl+W 关闭标签页。先启动 Attach 或 Debug 并等待网页控制启用。未配对时命令会提示，其他工程的会话不会接收表达式。

- 内置调试器和自动打开网页只依赖 Haltd。两个编辑器命令需要 Winc 的 PATH 中有 Node.js，开发版已在 Node 24 验证。命令仅在触发时运行，没有常驻进程或 npm 依赖。源码版引用仓库里的[共享解析器](../sdk/editor/exprExtractCore.mts)，请直接加载仓库中的插件目录。
- Winc 通过标准输入把当前编辑器缓冲区交给脚本，包括尚未保存的修改。脚本在本地换算行列，复用 VS Code 的表达式提取逻辑。工作台只接收表达式和目标视图。Haltd 不接收文档、上下文或光标位置。工作台的授权、采样计划和符号检查仍然生效。
- 使用 `workbenchActions: true` 开启[配对工作台转发](ws-protocol.md#workbenchadd)。连接关闭、重新附加或重载后旧凭据失效。自定义端口时让 Winc 与调试器使用相同的 `HALTD_PORT`。工程中无需调试状态文件。

## 安装与配置

1. 在 Winc 使用的环境中检查 `haltd --version`、`haltd dap --help`、`cmake --list-presets=all`、`clangd --version`。使用包含 WebUI 配对改动的 Haltd 构建（本仓库 0.10.2），并确认交叉编译器和 preset 指定的构建工具可用。
2. 在 Settings → Plugins 中启用 C/C++ 支持，使用 Add Plugin 选择包含 `plugin.json` 的 [haltd 目录](examples/winc/haltd/)。Winc 0.4.0 的[调试器解析器](https://github.com/DEEIX-AI/Winc/blob/v0.4.0/crates/winc-config/src/plugin/debugger.rs)要求完整的 `process` 权限，范围包括运行任意程序。只安装已审查的清单，检查 PATH 和工程构建命令。脚本在本地运行，升级时同时核对脚本和解析器。
3. 将 [run.json](examples/winc/run.json) 的条目合入工程根的 `.winc/run.json`。示例要求 configure 和 build 两种 preset 都叫 Debug。首次 Configure 后再 Build，日常直接 Debug。Winc 的 [debug.build](https://github.com/DEEIX-AI/Winc/blob/v0.4.0/crates/winc-config/src/run/debug.rs) 接受命令行，不能引用运行配置名称，因此两处引用同一条 build preset 命令，具体编译参数只维护在 CMake。
4. 在工程根的 `.haltd/project.yaml` 中核对目标。下例仅适用于对应的芯片和产物，探针序列号等本机设置放进 `.haltd/local.yaml`。已有工程保留原配置。

```yaml
target:
  device: STM32F103C8
  elf: build/Debug/screen.elf
  flash: changed
  runToMain: true
```

5. 将下段合入工程根的 `.clangd`，目录相对该文件。若已有编译数据库选择机制，沿用一个即可。先核实 ELF 对应板上固件，再用 Attach 检查符号和调试输出。首次 Debug 前核对探针和设备。

```yaml
CompileFlags:
  CompilationDatabase: build/Debug
```

**工程有 BSP 子目录时**，若整个项目都在 BSP 下，直接打开 BSP 最简单。若还要编辑同级算法代码，打开仓库根，保留根目录的 `.haltd`、`.winc` 和 `.clangd`。将两项运行配置的 `cwd` 设为 `BSP`，调试的 `build` 用 `cmake -E chdir BSP cmake --build --preset Debug`，把 ELF 和数据库路径都加上 `BSP/` 前缀。调试的 `cwd` 只影响适配器参数，不能改变前置构建目录。

**交叉编译头文件找不到时**，查看 `compile_commands.json` 里实际使用的编译器。在 Winc 用户设置的 `lsp.commands` 中给 `c` 和 `cpp` 选择相同的 clangd 命令。下面的路径仅适用于这两个受信任的编译器。若已有 clangd 启动参数，合并保留。

```text
clangd --query-driver=/usr/bin/arm-none-eabi-gcc,/usr/bin/arm-none-eabi-g++
```

用同一命令追加 `--check=实际源文件路径`，核对日志里加载的数据库和系统头路径。避免全路径通配授权。数据库由 [CMake 的 Makefile 或 Ninja 生成器](https://cmake.org/cmake/help/latest/variable/CMAKE_EXPORT_COMPILE_COMMANDS.html)导出。参见 [clangd 数据库选择](https://clangd.llvm.org/config#compilationdatabase)和[交叉编译系统头](https://clangd.llvm.org/guides/system-headers)。

## screen 工程排错与板上验证

在项目根目录按顺序使用 **CMake · Configure Debug** 和 **CMake · Build Debug**。保留 Winc 全局设置时，CMake 插件栏的普通「构建」与运行配置中的「Build Debug」可能执行不同命令。

| 症状 | 核对方法与处理 |
| --- | --- |
| 普通构建报 `missing CMakeCache.txt` | 本机普通构建调用 `cmake --build build --config Debug`，而 preset 写入 `build/Debug/CMakeCache.txt`。使用 `cmake --build --preset Debug`。不要把子目录缓存复制到父目录 |
| 从其他机器复制后怀疑缓存失效 | 比较缓存里的 `CMAKE_HOME_DIRECTORY`、`CMAKE_CACHEFILE_DIR`、生成器与工具链。确实指向旧路径时只重配相应 preset 的生成目录。screen 当前缓存的两个目录均对应 Linux 本机 |
| Winc 只在 C++ 文件中报大量缺头文件错误 | 检查 `lsp.commands.cpp` 是否指定 `--compile-commands-dir=build`。该参数会妨碍使用 `.clangd` 的 `build/Debug`。保持全局配置时，可在 Linux 工程根执行 `ln -s Debug/compile_commands.json build/compile_commands.json`，只在链接位置尚无文件时创建。删除整个 build 目录后需恢复链接 |
| 接着 J-Link 却报选择器不是数字 | 检查 `.haltd/local.yaml` 中旧的 ST-Link 选择。先用 `haltd probe list --json` 核对，再执行 `haltd probe select --kind jlink --selector <数字序列号>`。机器选择不进 Git |
| 可以 Attach，编辑器没有反汇编能力 | 检查 Winc 的 PATH 对应二进制以及连接的 daemon。用 `haltd plugin --help` 核实存在 `disassemble`，启用插件后重新协商 DAP。相同版本号可能对应不同提交 |

使用 CMake 插件栏时，若只想影响当前项目，在命令面板依次执行 **CMake：按预设配置** 和 **CMake：按预设构建**，均选 Debug。按住 Alt 选择命令可重新选择。若要让普通构建按钮也使用 preset，在用户设置的插件 CMake 下开启 **使用预设**（`plugins.settings.winc.cmake.usePresets`）。这是全局开关。

Winc 0.4.0 的[工程级插件字段](https://github.com/DEEIX-AI/Winc/blob/v0.4.0/crates/winc-config/src/config/plugins.rs)仅支持启用开关。不要指望把 `plugins.settings.winc.cmake.usePresets` 写入工程就能改变工具栏。

2027-01-01 在 STM32F103C8、J-Link V9、SWD 4 MHz 上实测，Debug 占用 Flash 60064 B、RAM 19728 B。PATH 版通过示例清单的 `haltd dap` 和 `commonArguments` 完成 Attach、读取 main、生成工作台链接。开发版单独验证 DAP 反汇编、配对 WS 目标与 ELF 对照和指令步入。全程没有下载或复位。向量表结束到代码起点的 4 字节空隙为 FF，核对映像时应区分段间填充和实际代码。详见[运行中读取测量](disassembly.md#运行中-flash-快照)。

## 接入边界与授权

- Winc 负责保存、运行终端、构建结果和标准 DAP。清单的 `commonArguments` 同时传入工程根、`webControl: true`、`openWebUI: true` 和 `workbenchActions: true`，[运行条目可覆盖默认值](https://github.com/DEEIX-AI/Winc/blob/v0.4.0/crates/winc-app/src/app/debug/launch.rs)。Haltd 从工程根解析 `target.elf`，避免把当前编辑的 C 文件当成可执行文件。
- Haltd 守护进程独占探针。Winc、VS Code 和其他宿主共用[工作台协议](ws-protocol.md)。RTT、Live Watch、SVD、波形和写入校验继续由现有 WebUI 与服务端处理。首版没有第二套探针连接、语言服务或寄存器树。
- Winc 的插件权限、工程命令信任与网页控制分开管理。Winc 可能在首次运行或配置内容变化时确认命令。清单默认让本机 Haltd 在 Attach 或 Debug 配置成功后打开浏览器。首次更新后重启 Winc，确保旧守护进程已退出。若浏览器未启动，请在 120 秒内打开控制台中的一次性链接。若要只保留链接，在工程的 `.winc/run.json` 对应调试条目中加 `"openWebUI": false`。固件重载仅打印新链接。普通操作无需逐次审批，复位和强制读取有副作用的寄存器仍保留确认。
- 控制台可能留有输出，勿分享含链接的日志。刷新、断线或重启后需重新配对。共享演示可在对应调试条目写 `"webControl": false` 禁用链接。详见[配对与恢复](webui.md)。

## 第二阶段 · 只补工程选择与切换

首版固定一个 Debug preset。多目标项目再引入一个 Winc 主进程，提供以下交互。它不参与 DAP 转发。

1. **状态栏**用 `winc/setStatus` 显示当前目录、preset 与固件，例如 `BSP · Debug · imu.elf`。通过命令面板或状态栏按钮触发 `winc/showPick`，按当前工作区列出已发现的根目录和 BSP。打开陌生工程时只读配置，用户触发后才运行 CMake。
2. **选择固件**先由 CMake 枚举 preset，配置时通过 File API 的 codemodel 读取可执行目标及产物。只在有歧义时让用户选目标。输出包含源码根、构建 preset、构建目录、ELF、编译数据库路径。多配置生成器还需选择 configuration。缺少对应 ELF 或数据库时明确提示，不按时间戳猜最新文件。
3. **切换配置**在调试期间禁止切换。切换前展示变更，保留用户已有条目和注释。构建成功并验证路径后再同步 Winc 构建命令、Haltd ELF 和 clangd 数据库。覆盖已有手写规则前需用户选择。失败保留上次可用配置。只在切换时更新，避免每次启动更改 Winc 已信任的命令。多宿主需要此能力时，共享 CMake 解析和校验，编辑器只做选择与落盘。
4. **远端工作区**需要单独设计端口转发。当前自动打开使用守护进程所在机器的桌面，远端请关闭 `openWebUI`。

## 验证编辑器命令

在仓库根目录使用 Node.js 24 运行以下命令，无需连接探针。

```sh
node --test docs/examples/winc/haltd/add.test.mjs
```

测试按插件清单启动脚本，用本地模拟服务检查未保存文本中的光标和选区。它覆盖 CRLF、Unicode 列号、无效位置和工程不匹配的情况，还会检查请求中没有附带源文件内容。CI 在 Linux 和 Windows 上运行此测试。共享解析器的单元测试和覆盖率由 `vscode-ext` 的 `npm run test:coverage` 统一执行。

## 联调验收

- 用 Attach 打开配对网页。在 `screen` 工程中将光标放到 `uwTick` 上，先按 Ctrl+Alt+W 检查 Live Watch 的值，再按 Ctrl+Alt+G 检查 Timeline 曲线和活动预设。两次操作共用同一次配对。关闭网页后再次发送，确认命令提示需要配对。

- 用根目录工程和 BSP 工程各跑一次 Configure、Build、Attach。检查 clangd 宏、头文件、断点源码和 ELF 来自同一 preset。
- 制造一次编译失败，确认 Winc 留在构建终端，未连接探针或烧写旧 ELF。修复后 Debug 到 main，验证断点、单步、继续和 Restart。
- 配对一次后连续发送 RTT、修改可写参数和按需展开 SVD，确认目标持续运行。复用旧链接或关闭网页控制时不得取得写权限。
