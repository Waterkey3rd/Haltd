# Haltd 用户使用指南与全量自定义手册

> **中文** | [English](usage.en.md)
>
> **首次上手？** 建议先看 **[5 分钟快速上手](quickstart.md)**（覆盖 J-Link / probe-rs / XR-DAP 三条路径），专题页面见 **[信息面板](info-panel.md)**、**[WebUI 导览](webui.md)** 与 **[常见问题排查](troubleshooting.md)**；本文档作为全量参考手册保留。

`Haltd` 是面向 STM32（ARM Cortex-M）的开源 J-Link 调试后端、VS Code 扩展与命令行工具，采用「常驻后台进程 + DAP + WebSocket 数据通道」架构。除断点、`-O2` 单步、HardFault 译码与 FreeRTOS 任务感知外，还提供**一键工程配置**、**源码免框选智能链式+命名空间取词**、**官方 CMSIS-SVD 自动拉取缓存**、**Ozone 风格 Live Watch**、**1 kHz 高速波形 Timeline** 与**结构化 RTT 解码**。

## 目录

- [1. 环境准备与安装](#1-环境准备与安装)
- [2. 快速开始与一键配置项目](#2-快速开始与一键配置项目)
- [3. 源码级调试与免框选智能取词](#3-源码级调试与免框选智能取词)
  - [免框选链式取词与外层 Namespace 自动补齐](#免框选链式取词与外层-namespace-自动补齐)
  - [断点、数据观察点与 Fault 捕获](#断点数据观察点与-fault-捕获)
- [4. 不停机实时观测（Live Watch & Timeline）](#4-不停机实时观测live-watch--timeline)
  - [Live Watch](#live-watch)
  - [Timeline 示波器](#timeline-示波器)
- [5. FreeRTOS、双调试器同步与自动 SVD 外设视图](#5-freertos双调试器同步与自动-svd-外设视图)
- [6. 全量自定义参考手册（Customization Reference）](#6-全量自定义参考手册customization-reference)
  - [6.1 VS Code 扩展设置（`settings.json`）](#61-vs-code-扩展设置settingsjson)
  - [6.2 快捷键全表与自定义改绑（`keybindings.json`）](#62-快捷键全表与自定义改绑keybindingsjson)
  - [6.3 启动与附加配置（`.vscode/launch.json`）](#63-启动与附加配置vscodelaunchjson)
  - [6.4 官方项目配置与本地目录规范（`.haltd/project.yaml` / `.haltd/local.yaml`）](#64-官方项目配置与本地目录规范haltdprojectyaml--haltdlocalyaml)
  - [6.5 自定义 C++ 类型美化规则（`.haltd/visualizers.lua`）](#65-自定义-c-类型美化规则haltdvisualizerslua)
  - [6.6 自定义 RTT 结构化解码（`.haltd/rtt.yaml` 与 Lua 解码器）](#66-自定义-rtt-结构化解码haltdrttyaml-与-lua-解码器)
  - [6.7 工作区预设与持久化状态文件（`.haltd/timeline-presets.json` / `state.json`）](#67-工作区预设与持久化状态文件haltdtimeline-presetsjson--statejson)
  - [6.8 芯片家族 Profile（`devices/*.yaml`）与环境变量/缓存目录](#68-芯片家族-profiledevicesyaml与环境变量缓存目录)
- [7. 完整实战案例：七轴机械臂重力补偿数据采集](#7-完整实战案例七轴机械臂重力补偿数据采集)
- [8. 命令行（CLI）、AI Skill 闭环工作流与常见问题](#8-命令行cliai-skill-闭环工作流与常见问题)

---

## 1. 环境准备与安装

### 前置依赖

- **操作系统**：Linux x64 或 Windows 10 / 11 x64
- **SEGGER J-Link 软件包**：提供运行时动态加载的 J-Link 驱动与动态库
  - Linux：默认查找 `/opt/SEGGER/JLink/libjlinkarm.so` 或系统库路径
  - Windows：默认从注册表 `Software\SEGGER\J-Link` 查找 `JLink_x64.dll` 或系统搜索路径
- **VS Code**：1.90 或更新版本

使用预打包的发布包时，不需要在本机安装 Rust、Node.js 或 VC 运行库。

### 安装 VS Code 插件

发布包中的 `.vsix` 已内置对应平台的 `haltd`（或 `haltd.exe`）可执行文件：

```bash
# Linux x64
code --install-extension haltd-<版本>-linux-x64.vsix

# Windows x64
code --install-extension haltd-<版本>-win32-x64.vsix
```

也可以在 VS Code 扩展面板右上角的 `...` 菜单中选择「从 VSIX 安装」。如果使用了 VS Code 配置文件（Profile），可在命令后加上 `--profile <名称>`。

> 如需单独在终端使用 `haltd` CLI，可将压缩包中的 `haltd` / `haltd.exe` 放入 `PATH`（扩展默认也会查找自身内置目录与 `~/.cargo/bin/haltd(.exe)`）。

---

## 2. 快速开始与一键配置项目

1. 编译固件时保留 DWARF 调试信息（GCC / Clang 开启 `-g`，支持 `-O2` 优化）。
2. 在 VS Code 打开工程目录，按 `Ctrl+Shift+P` 运行 **`Haltd: Configure Project`**（或在 Run and Debug 视图点击「create a launch.json file」选择 **Haltd (J-Link / probe-rs / XR-DAP)**）；如需切换探针（本地 Auto、USB、按需扫描局域网 XR-DAP 或手动输入），运行 **`Haltd: Select Debug Probe`**：
   - **第 1 步（选芯片）**：扩展自动扫描工程中的 `*.ioc`、`CMakeLists.txt`、`Makefile`、`*_FLASH.ld` 提取芯片线索并置顶提示，你只需确认目标芯片型号（例如 `STM32H723VG`、`STM32G474RE`、`STM32F103C8`）；
   - **第 2 步（自动搜索 ELF）**：自动扫描工程中的 ARM 32-bit ELF（过滤宿主机产物）。命中唯一文件时直接选中；存在多个 `.elf`（如 `Debug` / `Release`）时弹出列表交由你选择；尚未编译时根据 `CMakePresets.json` / `CMakeLists.txt` / `Makefile` 推导预期路径供确认；
   - **第 3 步（写入 `.haltd/project.yaml` 与极简 `.vscode/launch.json`）**：将芯片型号、ELF 路径、接口速率与构建命令写入团队共享的 **`.haltd/project.yaml`**（并自动配置 `.haltd/.gitignore`）；同时自动关联 `.vscode/tasks.json` 中的默认构建任务，向 `.vscode/launch.json` 合并写入极简调试入口（不重复写 `device`/`elf`，也不破坏已有注释与其他调试器配置）：
     - **`Haltd: Build & Debug`**：`request: "launch"`（默认从 `.haltd/project.yaml` 继承 `runToMain: true` 与 `flash: changed`），支持 `F6` Build & Reload；
     - **`Haltd: Attach`**：`request: "attach"`，不复位、不烧录，直接附着正在运行的板子。
   - **第 4 步（后台预缓存 SVD）**：立即在后台从官方仓库拉取对应型号的 CMSIS-SVD 文件存入全局缓存。
3. 接好调试探针与目标板，按 **`F5`** 开始调试。

---

## 3. 源码级调试与免框选智能取词

| 基础调试操作 | 默认快捷键 | 说明 |
|---|---|---|
| 开始 / 继续 | `F5` | 按所选配置启动或恢复运行 |
| 单步跳过 / 进入 / 跳出 | `F10` / `F11` / `Shift+F11` | 支持 `-O2` 内联函数虚拟栈帧展开与 `<optimized out>` 提示 |
| **编译并重新加载（Build & Reload）** | `F6` | 先执行 `preLaunchTask` 编译，成功后再增量烧写并重绑断点与监视 |
| 重启 | `Ctrl+Shift+F5` | 复位并重新进入启动流程 |
| **加入 Live Watch** | **`Ctrl+W`**（macOS `Cmd+W`） | 仅在 Haltd 调试中且焦点在代码编辑区生效（支持免框选智能取词） |
| **加入 Timeline (HSS)** | **`Ctrl+G`**（macOS `Cmd+G`） | 代码编辑区与 Live Watch 表内均可按此键直接送入 1 kHz 采样 |

### 免框选链式取词与外层 Namespace 自动补齐

在 C/C++ 源码中把光标放到变量名上直接按 **`Ctrl+W`**（加入 Live Watch）或 **`Ctrl+G`**（加入 Timeline）时，无需提前拖选整段文本：

1. **有框选优先**：若当前存在选中文本，100% 原样采用所选文本（方便手动框选算术表达式如 `g_adc * 3.3f / 4096.0f` 或解引用 `*g_ptr`）。
2. **左侧链条轻量扩展**：未框选时，从光标所在位置沿左侧的 **`.`、`->`、`::`、`[i]`**（含嵌套下标、模板实参 `Type<T>::member` 与多行断行）自动溯源，且**只向左扩展、不向右吞并**：
   - 光标在 `g_ctrl.pid[2].gain` 的 `pid` 上按 `Ctrl+W` → 提取 `g_ctrl.pid`；
   - 光标在 `gain` 上按 `Ctrl+W` → 提取 `g_ctrl.pid[2].gain`；
   - **下标内向外吸附**：光标放在数组下标内（无论是数字 `g_arr[2]` 的 `2`、变量 `g_arr[idx]` 的 `idx`，还是嵌套 `a[b[i]]`）按快捷键时，统一向外吸附到最外层 `]`，直接取出完整元素 `g_arr[idx]` / `a[b[i]]`；
   - **严守边界**：不会向左吞入一元运算符（如 `*p->next` 光标在 `next` 取 `p->next`），也不会错误截断函数调用返回值链（如 `get().field`）。
3. **自动补齐外层 Namespace / 类作用域**：自动调用 VS Code 内置 `vscode.executeDocumentSymbolProvider` 获取光标所在外层 `namespace`、`class`/`struct`（含 `.cpp` 中的类外成员函数定义 `ns::Cls::fn`）及函数作用域，过滤匿名命名空间后生成由内向外的候选列表：
   - 调试连接中通过后端 `symbols.resolve` 无副作用精确消歧：**优先命中当前最内层命名空间变量**，如果当前命名空间内写的是全局 C 变量（如 `uwTick`、`hadc1`），会自动跳过不存在的前缀精确落回全局符号，**绝不误伤全局 C 变量**；
   - 若固件中某处唯一变量（如类静态成员 `Widget::s_count`）被短名引用，也会自动规范化补全为完整限定名；
   - 若你显式写了前导全局限定 `::g_var`，则会严格保留全局匹配语义。

> **关于 `Ctrl+W` 与原生关闭标签页**：`Ctrl+W` 绑定限定了 `inDebugMode && debugType == 'haltd' && editorTextFocus`。未在 Haltd 调试中，或焦点在终端 / 侧边栏 / Live Watch 面板时，`Ctrl+W` 仍执行原生关闭标签页。若希望在调试中继续用 `Ctrl+W` 关标签页，可在 [6.2 节](#62-快捷键全表与自定义改绑keybindingsjson) 查看改绑方式。

### 断点、数据观察点与 Fault 捕获

在行号左侧点击设置断点，右键「Edit Breakpoint」可配置条件、命中次数或日志点（可自由组合）：

| 类型 | 示例 | 效果 |
|---|---|---|
| 条件 | `count > 10 && g_state.items[2].gain != 0` | 表达式为真才停 |
| 命中次数 | `5`、`>5`、`>=5`、`<5`、`<=5`、`%10` | 恰好第 5 次 / 大于 / 小于 / 每 10 次 |
| 日志点 | `tick={uwTick} mode={g_state.mode}` | 打印到调试控制台，不暂停目标 |

**表达式与使用注意点**：
- 支持算术、比较、逻辑、位运算、标量类型转换、成员、下标、取址（`&`）和解引用（`*`），不支持调用固件函数。
- 表达式内部整数按有符号高精度计算，无符号减法不会自动回绕（如 `count` 为 `0` 时 `count - 1` 得 `-1`）；如需 C 无符号语义请显式强转 `(uint32_t)(count - 1)`。
- 条件写错（如符号不存在）时会停下并给出原因，避免静默漏停。
- 条件断点由主机端判断，每次命中都会短暂停一下再恢复（单次约数毫秒），请勿放在高频中断里；高频场景建议使用 Timeline 或数据断点。
- 在行内单步经过日志点时不会输出日志。
- **硬件断点用完时**会自动改用 Flash 断点（需要探针具备 FlashBP 许可）；若不想写 Flash，可在 `.haltd/project.yaml` 中将 `flashBreakpoints` 设为 `never`。

**数据断点（Watchpoint）**：在 Variables 或 Live Watch 中右键变量即可设置读、写、读写触发的 DWT 硬件观察点（支持附加条件）。监视长度必须为 1/2/4 字节且按自身地址对齐。

**Fault 自动捕获与译码**：HardFault、BusFault、MemManage、UsageFault 默认开启捕获，可在 Breakpoints 视图开关。触发后会弹出 `CFSR` / `HFSR` / `MMFAR` / `BFAR` / `AFSR` 译码说明，并将调用栈直接定位到出错代码行（注：不精确总线错误 `IMPRECISERR` 无法精确指向触发指令）。

**周期计数**：每次停下时，状态栏会显示距离上一次停下经过的 `DWT_CYCCNT` 周期数与换算时间（暂停期间挂起的中断在恢复后会执行并计入其中）。

---

## 4. 不停机实时观测（Live Watch & Timeline）

以下功能基于 AHB-AP / HSS，不需要暂停目标。

### Live Watch

默认停靠于底部 **Panel**（`LIVE WATCH` 面板标签页，调试启动时自动切出；也可点击左下状态栏 `Live Watch` 按钮或执行 `Haltd: Open Live Watch` 打开），并可点击视图右上角 **Pop out** 按钮弹出到编辑区独立标签页（与源码左右分栏或拖到副屏，两处共享实时数据流，点 **Dock** 即可收回到面板）。调试期间原生 Watch 视图默认隐藏并将「Add to Watch」接管到 Live Watch。

- **多列树形表**：分列展示 `Expression`（变量名）、`Value`（当前值，行内紧随 `auto`/`dec`/`hex` 等可点击格式标签，切换零延迟）、`Type`、`Address`（含位段信息）与 `Rate`（刷新率）。可通过表头右键或 `haltd.liveWatch.columns` 开关列，拖拽分隔线调整列宽。
- **值变动新鲜度着色**：运行态数值跳变时立即高亮红字并平滑冷却（默认 `2500 ms`）；断点停机或单步后，本轮改变的变量保持静态红字提示直至下次运行。悬停数值单元格可查看「上次值 → 当前值」。
- **底部快速输入与 ELF 自动补全（支持离线解析）**：底部常驻 `+ Add expression…` 输入行，输入 2 个字符起自动联想 ELF 全局/静态符号、类型与地址；支持 `0–20 Hz` 独立调频（默认 `5 Hz`，`0` 表示仅停机时刷新）。**未启动调试时也会自动按 `.haltd/project.yaml` 的 `target.elf` 离线解析符号**，展示准确的类型、大小、位段、内存地址并可逐层展开结构体/数组成员（离线时数值统一显示为 `—`），重新编译生成新的 `.elf` 后自动刷新。
- **断点栈内变量分组（`Locals — #k func()`）**：断点停机或切换 Call Stack 栈帧时，Live Watch 顶部自动同步显示当前帧局部变量/形参（通过 DAP `scopes`/`variables` 获取，支持 `-O2` 合成结构体展开、停机变化标红、`dec`/`hex`/`bin` 等格式切换以及行内修改写回）；恢复运行后整组置灰保持 `stale` 对照直至下次停机；右键某局部变量可执行 **Pin to Live Watch**（函数内 `static` 变量直接转为符号 Watch，栈帧变量转为 `*(T*)0xADDR` 并给出栈帧生命周期提示）。
- **原位写回与多进制格式**：支持行内切换 `Default` / `Dec` / `Uint` / `Hex` / `Bin` / `Float` / `Char`；双击可写标量原位改值，支持 `0x`、`0b`、`_` 分隔符、字符字面量 `'A'` 与 C/C++ 枚举常量名（如 `STATE_RUN`）。
- **动态寻址与算术表达式**：运行期自动重解析 `*ptr`、`ptr->field`、`arr[idx]`（指针初始化前提示错误，非 NULL 后自动恢复）；支持 `g_adc * 3.3 / 4096.0`、`(reg >> 4) & 1`、`&g_motor` 等只读表达式监视。
- **观测到调试闭环**：Live Watch 行内右键支持下发 DWT 硬件观察点（Break on Write / Access / Read）、在内存视图打开对应地址，或直接按 **`Ctrl+G`** 送入 Timeline。
- **不调试时预先加入 Timeline**：在未调试的 C/C++ 源码编辑器或离线 Live Watch 中右键选择 **Haltd: Add to Timeline (HSS)**，会先离线展开并校验可绘图叶子信号后追加写入工作区 `.haltd/timeline-presets.json` 的当前激活预设（可通过 `Haltd: Open Timeline` 在离线清单查看/删减）；启动调试绑定成功后，若 Timeline 尚无信号则自动加载该 `activePreset` 并开始采集（全局快捷键 `Ctrl+W`/`Ctrl+G` 仅在调试态生效）。

### Timeline 示波器

采用参考 SEGGER Ozone Timeline / Data Graph 的多轨道同步示波器布局：每条轨道左侧为独立图例与控制栏（含来源标识 `HSS` / `POLL` / `RTT` 与数值读数），右侧为波形画布，底部共用时间轴与可拖拽游标手柄（`S` / `A` / `B`）。点击状态栏 `Timeline` 按钮、按 **`Ctrl+Shift+T`** 或执行 `Haltd: Open Timeline` 打开，也可在浏览器访问 <http://127.0.0.1:47110/timeline>。

- **添加信号与工作区预设（Presets）**：
  - 在源码或 Live Watch 按 **`Ctrl+G`**（或右键「Add to Timeline (HSS)」）、在顶部输入表达式回车（支持 2 字符以上 ELF 补全），或从左下角 `RTT` 抽屉拖拽信号到轨道/空白区新建轨道；结构体与数组自动展开（默认上限 64 路）。
  - 通过顶部 **Presets** 下拉框与保存按钮（或 VS Code 命令 `Haltd: Load Timeline Preset`）将信号、采样率、轨道分组、颜色与 Y 轴范围保存到工作区 `.haltd/timeline-presets.json`，支持**覆盖加载（Replace）**与 **`+` 追加（Append）**。
  - **在工具栏 `Sample` 下拉框选择采样率（`20 Hz` ~ `1 kHz`）后开始采集 HSS/Poll**（`Off` 时暂停采样；RTT 信号随固件写入到达）。

| 采样模式 | 说明 |
|---|---|
| `auto` | 优先走 HSS，超出探针带宽预算的部分自动转轮询 |
| `hss` | J-Link 高速采样（J-Link V9 最高 1 kHz，受块数与字节预算限制） |
| `poll` | 主机轮询读取，最高 100 Hz |
| `rtt` | 来自 RTT 解码通道的信号 |

**常用键鼠交互**：
- **滚轮**：横向滚动时间窗；`Shift + 滚轮`：缩放鼠标所在轨道 Y 轴；`Ctrl + 滚轮`：以鼠标位置为中心缩放时间轴。
- **拖动**：左键/中键拖动平移；`Shift + 左键拖动`：仅上下平移当前轨道 Y 轴；`Ctrl + 左键拖动`：框选放大时间区间。
- **游标与标签**：单击放置临时采样游标 `S`；`A` / `B` 键在悬停处放置测量游标（底栏显示 `Δt`、`1/Δt`、`ΔV`、`dV/dt`）；右键支持添加固定标签 `M1`, `M2`…；`Esc` 清除游标；`Space` 切换跟随/暂停；`Home`/`End` 跳首尾；`Ctrl+0` Fit 全部历史。
- **录制、5 分钟滚动保留与离线回放**：接入探针即自动将采样流式落盘至工程 `<workspace>/.haltd/recordings/rolling/`（默认保留最近 5 分钟，自动为 `.haltd/.gitignore` 添加 `recordings/`），即使探针意外拔线或调试中断也会封存已采集片段（Toolbar 提供 `Save 5m` 一键固化，并支持状态栏横幅恢复查看）。同时可在顶部录制源下拉框中切换回放 `Rolling (5 min)` 或 `saved/*.hlrec`（无探针离线状态下 VS Code 命令 `Haltd: Open Timeline` 也可直接加载已有录制回放）；手动点击 `Record` 停止后可直接在网页回放或**将 `.hlrec` 无损导出为 CSV**，点击 **`Export CSV`** 优先匹配 `Cursor A..B` 区间，支持仅可见信号、**Zero-Order Hold（零阶保持对齐）**、从 `0.000 s` 计时及原生「另存为」对话框。

---

## 5. FreeRTOS、双调试器同步与自动 SVD 外设视图

- **FreeRTOS Tasks 视图**：自动从 ELF DWARF 读取 TCB 与任务链表布局（支持 CM3 / CM4F / CM7），显示任务状态、优先级、剩余栈高水位及各任务独立调用栈。默认设置 `haltd.rtos.threadView` 为 `currentOnly`（Call Stack 仅聚焦当前线程/中断，所有任务在 `FreeRTOS Tasks` 视图查看）。
- **与 SEGGER Ozone 同时 attach**：支持同时连接同一开发板；当 Ozone 恢复运行、暂停或单步时，Haltd 自动同步真实状态与调用栈，并提醒硬件比较器占用冲突。
- **CMSIS-SVD 自动拉取缓存与 Peripherals 视图**：
  - 查找与获取优先级：**① 手工指定的 `svd` 路径**（`.haltd/project.yaml` / `.haltd/local.yaml` 或 `launch.json` 覆盖） → **② 全局本地缓存 `<cache_root>/svd/files/`** → **③ 本机已安装的 Ozone / STM32CubeCLT / STM32CubeIDE 目录** → **④ 后台自动从官方仓库拉取并缓存**（首选 ST 官方 `Open-CMSIS-Pack/STM32<Family>xx_DFP`，多厂商与二级回退 `cmsis-svd/cmsis-svd-data`）；
  - 启动 `F5` 时若本地尚未缓存对应芯片 SVD，后台异步下载校验通过后直接通过 `haltd/reloadSvd` 热挂载到当前调试会话并刷新 `Peripherals` 视图，**零阻塞启动速度**；也可随时执行命令 **`Haltd: Fetch / Refresh Device SVD`** 手动拉取或更新。
  - **读副作用保护**：自动屏蔽 `USART/UART/LPUART/SPI/I2S/I2C/ADC/SDIO/SDMMC/DCMI/SAI` 等外设的 `DR` / `RDR` / `RXDR` / `RXDATA` / `FIFO` 等寄存器以及带 `readAction` 的寄存器，显示 `<not read: reading changes it>`，避免打开外设视图就把数据读丢，需要时可右键手动读取，并支持按位段读改写。

---

## 6. 全量自定义参考手册（Customization Reference）

以下完整列出当前版本 Haltd 所有可定制配置、脚本接口、预设格式与环境变量。

### 6.1 VS Code 扩展设置（`settings.json`）

可在用户设置或工作区 `.vscode/settings.json` 中配置：

| 设置项 | 类型 | 默认值 | 说明 |
|---|---|---|---|
| `haltd.path` | `string` | `"haltd"` | `haltd` 可执行文件路径（默认依次查找插件内置 `bin/`、`~/.cargo/bin/` 与 `PATH`） |
| `haltd.replaceWatchView` | `boolean` | `true` | Haltd 调试期间隐藏 VS Code 原生 Watch 视图并将 Add to Watch 接管至 Live Watch |
| `haltd.rtos.threadView` | `"currentOnly" \| "currentFirst"` | `"currentOnly"` | Call Stack 呈现策略：`currentOnly` 仅显示当前运行核心/任务（Ozone 风格）；`currentFirst` 展开全部 FreeRTOS 任务 |
| `haltd.liveWatch.columns` | `string[]` | `["type", "address", "rate"]` | Live Watch 可选显示列（`Expression` 与 `Value` 强制常驻） |
| `haltd.liveWatch.freshnessDurationMs` | `number` (`0..10000`) | `2500` | 运行态数值变动后红色冷却持续毫秒数；设为 `0` 关闭时间渐变（仍保留停机变动标红） |
| `haltd.liveWatch.openOnDebugStart` | `boolean` | `true` | 启动 Haltd 调试会话时自动展开底部 Live Watch 面板 |
| `haltd.svd.autoDownload` | `boolean` | `true` | 未手工指定 `svd` 且本地无缓存时，自动从官方仓库拉取并缓存对应芯片 CMSIS-SVD |
| `haltd.svd.mirrorPrefix` | `string` | `""` | 自定义 GitHub Raw URL 加速前缀（内网代理或镜像场景使用，例如 `https://mirror.example.com/`） |

### 6.2 快捷键全表与自定义改绑（`keybindings.json`）

#### 全局与编辑器快捷键

| 快捷键 | macOS | 作用域（`when`） | 命令 ID | 功能 |
|---|---|---|---|---|
| `F6` | `F6` | `debugType == haltd` | `haltd.buildAndReload` | 编译 `preLaunchTask` 并增量重载 |
| `Ctrl+W` | `Cmd+W` | `inDebugMode && debugType == 'haltd' && editorTextFocus` | `haltd.addSelectionToWatch` | 免框选链式+作用域补全加入 Live Watch |
| `Ctrl+G` | `Cmd+G` | `inDebugMode && debugType == 'haltd' && editorTextFocus` | `haltd.addSelectionToTimeline` | 免框选链式+作用域补全加入 Timeline (HSS) |
| `Ctrl+Shift+T` | `Cmd+Shift+T` | `debugType == 'haltd'` | `haltd.openTimeline` | 打开 Timeline 面板 |

#### Live Watch 树表内快捷键（焦点在 Live Watch 表格内生效）

| 快捷键 | 功能 |
|---|---|
| `↑` / `↓` | 移动焦点行（`Shift+↑/↓` 连续多选，`Ctrl/Cmd+Click` 跳选） |
| `→` / `←` | 展开 / 折叠结构体（或在子成员按 `←` 跳回父节点） |
| `F2` / `Enter` | 可写标量进入原位改值；不可写但可展开行按 `Enter` 展开/折叠；`F2` 根节点表达式列可就地改表达式 |
| `Del` / `Backspace` | 删除选中监视项 |
| `Ctrl+G` / `Cmd+G` | 将选中行（支持多选）送入 Timeline (HSS) |
| `Ctrl+R` / `Cmd+R` | 为选中行快速调整刷新率（`0–20 Hz`） |
| `Ctrl+C` / `Cmd+C` | 复制选中项为 `expr = value` |
| `Ctrl+F` / `Cmd+F` | 唤醒表内过滤框 |
| `/` 或 `+` | 聚焦底部 `+ Add expression…` 快速添加行 |

#### 自定义改绑示例（`.vscode` 或用户 `keybindings.json`）

如果习惯在调试期间继续用 `Ctrl+W` 关闭编辑器标签页，可将其释放并改为 `Alt+W`：

```json
[
  {
    "key": "ctrl+w",
    "command": "-haltd.addSelectionToWatch",
    "when": "inDebugMode && debugType == 'haltd' && editorTextFocus"
  },
  {
    "key": "alt+w",
    "command": "haltd.addSelectionToWatch",
    "when": "inDebugMode && debugType == 'haltd' && editorTextFocus"
  }
]
```

### 6.3 启动与附加配置（`.vscode/launch.json`）

`.haltd/project.yaml`（配合 `.haltd/local.yaml`）现已作为官方配置单一事实源，`.vscode/launch.json` 仅作 VS Code 调试入口及按需临时覆盖。通过 `Haltd: Configure Project` 生成的极简 `launch.json` 为：

```jsonc
{
  "version": "0.2.0",
  "configurations": [
    { "name": "Haltd: Build & Debug", "type": "haltd", "request": "launch", "preLaunchTask": "CMake: build" },
    { "name": "Haltd: Attach", "type": "haltd", "request": "attach" }
  ]
}
```

全部可在 `launch.json` 中按需覆盖的字段：

| 字段 | 适用请求 | 类型 / 可选值 | 默认值 / 继承源 |
|---|---|---|---|
| `type` | `launch` & `attach` | `"haltd"` | 必填 |
| `request` | `launch` & `attach` | `"launch" \| "attach"` | `launch` 烧录/复位；`attach` 无侵入直接附着运行中目标 |
| `device` | `launch` & `attach` | `string` | **可选覆盖**，默认继承 `.haltd/project.yaml` `target.device` |
| `elf` | `launch` & `attach` | `string` | **可选覆盖**，默认继承 `.haltd/project.yaml` `target.elf` |
| `interface` | `launch` & `attach` | `"SWD" \| "JTAG"` | 可选覆盖，默认继承 `project.yaml` 或 `"SWD"` |
| `speed` | `launch` & `attach` | `number \| "auto"` | 可选覆盖，默认继承 `project.yaml` 或 `4000` kHz（满速 HSS 建议 `8000`–`12000`） |
| `flash` | `launch` | `"changed" \| "always" \| "never"` | 可选覆盖，默认继承 `project.yaml` 或 `"changed"` |
| `runToMain` | `launch` | `boolean` | 可选覆盖，默认继承 `project.yaml`（推荐 `true`） |
| `stopOnEntry` | `launch` | `boolean` | 可选覆盖，默认 `false`（优先级高于 `runToMain`） |
| `preLaunchTask` | `launch` | `string` | 调试前运行及 `F6` 触发的 `.vscode/tasks.json` 任务 `label` |
| `project` | `launch` & `attach` | `string` | 默认 `${workspaceFolder}/.haltd/project.yaml` |
| `svd` | `launch` & `attach` | `string` | 可选覆盖 `project.yaml` 中的 `svd`；缺省时自动走缓存/工具链/官方仓库自动拉取 |
| `dll` | `launch` & `attach` | `string` | 可选覆盖 `.haltd/local.yaml` `probe.dll`（兼容旧 `target.dll`） |
| `serial` | `launch` & `attach` | `number \| string` | 可选覆盖 `.haltd/local.yaml` `probe.selector`（兼容旧 `target.serial`） |
| `rtt.autoDecode` | `launch` & `attach` | `boolean` | 默认继承 `project.yaml` (`true`) |
| `rtt.autoTimeline` | `launch` & `attach` | `boolean` | 默认继承 `project.yaml` (`true`) |

### 6.4 官方项目配置与本地目录规范（`.haltd/project.yaml` / `.haltd/local.yaml`）

`.haltd/` 为 Haltd 跨所有客户端（CLI / Daemon / WebUI / VS Code / 其他 IDE）的官方数据与配置目录：
- **`.haltd/project.yaml`**（团队共享）：目标芯片、ELF、接口、默认速率、构建命令、调试冻结、采样、RTT、滚动录制、SVD、Visualizers；
- **`.haltd/local.yaml`**（个人本机覆盖，含 `probe` 以及同构的 `target` / `build` / `svd` 子集）：专门通过 `probe: { kind, selector, dll }` 存放本机探针类型与序列号/选择器（亦兼容旧 `target.serial` / `target.dll`）或临时更高的 `speed`，由 `.haltd/.gitignore` 自动忽略；
- **`.haltd/.gitignore`**：工具链自动幂等维护 `recordings/`、`runs/`、`state.json`、`local.yaml` 忽略条目。

```yaml
# .haltd/project.yaml（推荐提交 Git；个人 serial / dll 请放在 .haltd/local.yaml）
target:
  device: "STM32H723VG"                # 必填；支持 VS Code 补全、悬停与未知型号诊断
  family: stm32h7                      # 可选；内置 stm32f1 / stm32g4 / stm32h7 / stm32h74，默认按 device 推断
  elf: "build/firmware.elf"            # 固件 ELF 路径（推荐相对工作区根目录）
  interface: SWD                       # SWD | JTAG
  speed: 4000                          # kHz 或 "auto"
  flash: changed                       # changed | always | never
  runToMain: true

build:
  command: "cmake --build build"       # 可选；供 haltd project / AI Skill 获取构建命令

debug:
  freezeOnHalt: [iwdg1, wwdg1, tim1]   # 暂停时冻结的外设计数器，防止看门狗复位或 PWM 输出卡死
  flashBreakpoints: auto               # auto（HW用完切FlashBP） | never | always
  maskInterruptsOnStep: true           # 单步期间屏蔽外部中断，避免步进掉进 SysTick/通信中断
  vectorCatch: true                    # 捕获 HardFault / BusFault / MemManage / UsageFault

sampling:
  periodUs: 1000                       # 采样周期微秒数（亦可用 rateHz，或兼容旧 sampling.hss.periodUs）
  watchRateHz: 5                       # Live Watch 默认刷新率（0..20 Hz）

svd: path/to/custom.svd                # 可选，覆盖自动查找/缓存的本地 SVD 文件（相对工程根目录）
visualizers:                           # 可选，按顺序加载自定义 C++ 类型美化 Lua 脚本
  - .haltd/visualizers.lua

rtt:
  config: .haltd/rtt.yaml              # 默认即读 .haltd/rtt.yaml
  autoDecode: true
  autoTimeline: true

recording:
  autoRolling: true                    # 探针连接后自动将采样分段流式落盘至 .haltd/recordings/rolling/
  retentionSecs: 300                   # 滚动保留时长（秒，默认 5 分钟）
  maxSizeMb: 512                       # 滚动目录磁盘上限（MiB）
  segmentSecs: 10                      # 单个分段最大时长（秒）
  segmentMaxMb: 4                      # 单个分段最大体积（MiB）
  flushIntervalMs: 200                 # 缓冲刷盘周期（毫秒）
  syncIntervalMs: 1000                 # periodic sync_data() fsync 周期（毫秒）
```

> 本机个人覆盖示例（`.haltd/local.yaml`，不进 Git）：
> ```yaml
> probe:
>   kind: auto                           # auto | jlink | probe-rs | xrdap（支持整数或字符串 selector）
>   selector: "123456789"                # J-Link 序列号 / probe-rs VID:PID[:SN] / XR-DAP 显式前缀（usb:<SN> | serial:<port> | tcp:<host[:port]> | mdns:<SN>）；兼容旧 target.serial
>   dll: "/opt/SEGGER/JLink/libjlinkarm.so"
> target:
>   speed: 8000
> ```

#### 内置家族 `debug.freezeOnHalt` 可用外设名称速查表

> 对应仓内 `devices/*.yaml`（已内置编入 `haltd` 二进制）：

| Profile (`target.family`) | 适用器件前缀 | 可填写在 `freezeOnHalt` 中的外设名称 |
|---|---|---|
| `stm32f1` | `STM32F1*` | `iwdg`, `wwdg`, `tim1`, `tim2`, `tim3`, `tim4` |
| `stm32g4` | `STM32G4*` | `iwdg`, `wwdg`, `rtc`, `lptim1`, `i2c1`, `i2c2`, `i2c3`, `i2c4`, `tim1`, `tim2`, `tim3`, `tim4`, `tim5`, `tim6`, `tim7`, `tim8`, `tim15`, `tim16`, `tim17`, `tim20`, `hrtim1` |
| `stm32h7` | `STM32H7*`（除 H74/H75，如 `STM32H723`） | `iwdg1`, `wwdg1`, `rtc`, `lptim1`, `lptim2`, `lptim3`, `lptim4`, `lptim5`, `i2c1`, `i2c2`, `i2c3`, `i2c4`, `i2c5`, `tim1`, `tim2`, `tim3`, `tim4`, `tim5`, `tim6`, `tim7`, `tim8`, `tim12`, `tim13`, `tim14`, `tim15`, `tim16`, `tim17`, `tim23`, `tim24` |
| `stm32h74` | `STM32H74*` / `STM32H75*` | `iwdg1`, `wwdg1`, `rtc`, `lptim1`, `lptim2`, `lptim3`, `lptim4`, `lptim5`, `i2c1`, `i2c2`, `i2c3`, `i2c4`, `fdcan`, `hrtim`, `tim1`, `tim2`, `tim3`, `tim4`, `tim5`, `tim6`, `tim7`, `tim8`, `tim12`, `tim13`, `tim14`, `tim15`, `tim16`, `tim17` |

### 6.5 自定义 C++ 类型美化规则（`.haltd/visualizers.lua`）

Haltd 已内置对以下类型的开箱即用美化：`units::unit_t`、`Eigen::Matrix` / `Quaternion`、`std::array` / `std::tuple` / `std::optional` / `std::variant` / `std::span` / `std::basic_string_view<char>`、`etl::vector` / `ivector` / `array` / `string`。

通过 `.haltd/project.yaml` 的 `visualizers` 挂载项目级 Lua 文件后，后注册的 `visualizer { ... }` 规则**优先级高于内置规则**。

#### 规则接口与全部宿主方法

```lua
visualizer {
  -- Lua 模式，匹配 DWARF 的全限定类型名（经 strip typedef/cv 后的真实类型名）
  match = "^MyNs::RingBuffer<(.+), (%d+)>$",

  -- 可选：返回列表摘要字符串（captures 为 match 捕获组数组）
  summary = function(v, captures)
    local cap = tonumber(captures[2])
    local cnt = v:field("count_"):num()
    return string.format("size=%d/%d", math.floor(cnt), cap)
  end,

  -- 可选：返回子成员列表。
  -- resolving == true 表示正在为 Live Watch / Timeline 静态解析子表达式地址（如 buf[0]），
  -- 此时即使容器当前为空/未就绪，也建议返回潜在子成员以允许预先绑定。
  children = function(v, captures, resolving)
    local elems = v:field("storage_"):elements()
    local cnt = resolving and #elems or math.min(#elems, math.floor(v:field("count_"):num()))
    local out = {}
    for i = 1, cnt do
      out[#out + 1] = { name = "[" .. (i - 1) .. "]", value = elems[i] }
    end
    return out
  end,
}
```

**值句柄 `v` 可用方法全表**：

| 方法 | 返回值 / 说明 |
|---|---|
| `v:field(name)` | 返回结构体成员句柄（支持继承基类成员）；不存在则抛错并回退默认渲染 |
| `v:has(name)` | 返回 `boolean`，判断结构体是否拥有成员 `name` |
| `v:num()` | 将整数、枚举、布尔、浮点或指针读取为 Lua 数值 |
| `v:str()` | 复用 Rust 默认渲染器格式化该子成员摘要字符串 |
| `v:type()` | 返回该句柄的 C/C++ 类型名 |
| `v:deref()` | 解引用指针或引用（等同 `v:at(0)`） |
| `v:at(index)` | 按指针目标步长偏移 `index` 个元素并返回句柄 |
| `v:pointee_size()` | 返回指针/引用目标类型的字节大小 |
| `v:cstring(len)` | 将 `char*` 指针指向的最多 `len` 字节读取为字符串 |
| `v:elements()` | 展开数组或静态容器的所有直接子元素句柄列表（1-based Lua 数组） |
| `v:tuple()` | 按元素索引提取 `std::tuple` 成员句柄列表 |

> **虚拟子成员直达表达式（`VirtualMembers`）**：规则返回的 `{ name = "value", value = ... }` 或 `[0]` 会直接成为合法路径段。例如自定义 `std::optional<T>` 或你自己的封装类暴露出 `value` 后，可以直接在 Live Watch / Timeline 中输入 `g_opt.value` 持续采样。

### 6.6 自定义 RTT 结构化解码（`.haltd/rtt.yaml` 与 Lua 解码器）

只要 ELF 中包含 `_SEGGER_RTT` 符号或存在 `.haltd/rtt.yaml`，即自动启用 RTT。**未配置 `rtt.yaml` 时启用零配置自动解码**：
1. **`auto-struct`**：固件调用 `SEGGER_RTT_ConfigUpBuffer` 时将通道名命名为 `Type`、`struct:ns::Type` 或 `Type@0xA55A`（带 `@0x...` 时启用同步字对齐与丢帧重同步；不带 `@0x...` 且无 `sync` 字段时要求固件使用 `SEGGER_RTT_MODE_NO_BLOCK_SKIP` 模式），自动按 DWARF 布局解码结构体全部数值字段为 `<通道名>.<字段>`。
2. **`auto-text`**：其余上行通道保留完整终端文本输出，同时逐行自动提取 `name=value` / `name: value` 数值（忽略 `0x` 十六进制与 `1.2.3` 版本号，每通道最多追踪 32 个信号）。

#### 显式配置 `.haltd/rtt.yaml` 全格式示例

```yaml
controlBlock: auto                 # auto（读 ELF _SEGGER_RTT 地址）或明确十六进制如 0x24000000
channels:
  0:
    name: log
    type: text
    ansi: true
  1:
    name: sysview
    type: systemview
    file: build/trace.SVDat
  2:
    name: telemetry
    type: struct
    sync: 0xA55A                   # 同步字；结构体中可选含 seq 字段用于统计丢帧
    struct: TelemetryFrame         # ELF 中结构体/类全限定名
    timestamp:                     # 可选：借助硬件周期计数器消除 USB 批量抖动
      field: cyccnt
      clockHz: 550000000
    timeline:                      # 可选：筛选要推入 Timeline 的字段（默认全部数值字段）
      - jointPos[0..6]             # 支持 [a..b] 闭区间展开
      - { expr: loopUs, group: timing }
  3:
    name: metrics
    type: text-regex
    group: control                 # 可选默认分组轨道
    pattern: 'err=(?P<err>-?\d+(?:\.\d+)?)\s+iq=(?P<iq>-?\d+(?:\.\d+)?)'
  4:
    name: motor
    type: lua
    script: .haltd/decode_motor.lua
```

#### 自定义二进制协议 Lua 解码器（`.haltd/decode_*.lua`）

当 `type: lua` 时，脚本需定义全局函数 `decode(bytes, state)`：
- `bytes`：本次从 RTT 通道新读到的原始二进制字节串；
- `state`：持久化 Lua 表，由 Haltd 跨多次调用自动保留，可用于拼接跨包残帧 `state.buf`；
- 返回值：Lua 数组，每项为 `{ 信号名(string), 相对时间戳秒数(number 或 nil), 数值(number) }`。

```lua
-- .haltd/decode_motor.lua：解析 [0xAA, 0x55, iq_i16_le, id_i16_le] 6 字节小端定长帧
function decode(bytes, state)
  local buf = (state.rest or "") .. bytes
  local out = {}
  local pos = 1
  while pos + 5 <= #buf do
    local b0, b1 = buf:byte(pos, pos + 1)
    if b0 == 0xAA and b1 == 0x55 then
      local iq = string.unpack("<i2", buf, pos + 2) * 0.01
      local id = string.unpack("<i2", buf, pos + 4) * 0.01
      out[#out + 1] = { "motor.iq_A", nil, iq }
      out[#out + 1] = { "motor.id_A", nil, id }
      pos = pos + 6
    else
      pos = pos + 1
    end
  end
  state.rest = buf:sub(pos)
  return out
end
```

### 6.7 工作区预设与持久化状态文件（`.haltd/timeline-presets.json` / `state.json`）

- **`.haltd/timeline-presets.json`**：由 Timeline 工具栏 `Presets` 管理，记录 `activePreset` 与各组预设的 `rateHz`、`division`、`splitLanes`、`showBands`、`signals`（含 `kind`/`expr`/`mode`/`group`/`color`/`hidden`）与 `tracks`（Y 轴范围与折叠高度）。
- **`.haltd/state.json`**：由 Live Watch 自动持久化保存 `watches`（`expr`、`rateHz`、`format`）与 `liveWatch`（`visibleColumns`、`columnWidths`、`formats`）。
- **Git 版本控制建议**：推荐提交 `.haltd/project.yaml`、`.haltd/rtt.yaml`、`.haltd/visualizers.lua`、`.haltd/timeline-presets.json` 和 `.haltd/.gitignore`；而 `recordings/`、`runs/`、`state.json`、`local.yaml` 已自动列入 `.haltd/.gitignore` 保持本机隔离。

### 6.8 芯片元数据（`crates/targets` + `devices/*.yaml`）与环境变量/缓存目录

基础 Flash/RAM 布局取自 probe-rs 内置 Registry。`haltd devices` 合并 Registry 和可用的 J-Link 目录，来源不代表可调试或可烧录。子串搜索只返回候选；内存图只接受唯一完整型号或声明的包型（如 `STM32H743IIT6` 对应 `STM32H743II`）。J-Link 仍收到原始型号。没有确定的内存图时不再套用系列代表型号。`devices/<family>.yaml` 只管连接初始化和外设冻结，独立于芯片库。

从 0.9.3 迁移：F1/G4 中曾共用同一容量的不同型号现在分开，F4 的非易失区和 L4/H7 的分区以 Registry 为准。H743 不再额外推定 D2 别名和 4 KiB 备份 SRAM。H745/H747 的多核布局不再视作单核 H743。使用完整目标名，并按实际内存图检查采样范围。

**全局缓存与环境变量**：

| 环境变量 | 默认值 / 作用 |
|---|---|
| `HALTD_CACHE_DIR` | 覆盖全局缓存根目录（Linux 默认 `$XDG_CACHE_HOME/haltd` 或 `~/.cache/haltd`，Windows 默认系统「文档」目录下的 `haltd`） |
| `HALTD_PROBE` | 覆盖探针后端选择（`auto` \| `jlink` \| `probe-rs` \| `xrdap`） |
| `HALTD_XRDAP_TCP_DEPTH` | 测试功能：显式设置 XR-DAP TCP `SUB_READ` 预取深度（`1..=4`，默认 `1`） |
| `HALTD_DLL` | 显式指定 `libjlinkarm.so` / `JLink_x64.dll` 路径 |
| `HALTD_DEVICE` | 覆盖命令行工具默认芯片型号（默认 `STM32H723VG`） |
| `HALTD_LOG` | CLI 日志级别过滤（如 `info`、`jlink=trace`；后台 `serve.log` 固定输出 `info`） |

缓存根目录内部划分：`index/`（ELF `blake3` 符号索引缓存）、`svd/`（`files/` 存放官方 `.svd`，`index/` 存放仓库清单缓存）、`recordings/`（默认 `.hlrec` 与 CSV 目录）、`serve.log`（常驻后台服务日志）。

---

## 7. 完整实战案例：七轴机械臂重力补偿数据采集

本节以一个真实的 **STM32H723VG + C++20 + SheriffOS/FreeRTOS 七轴双臂机器人固件** 为例，演示如何从零接入 Haltd、在 `App/src/thread.cpp` 中一步提取 `ConceptArm::leftArm` 监视其动力学补偿量，再挑选关键关节变量送入 Timeline 做 1 kHz 同步采集与 CSV 导出。

### 背景与工程结构

该工程使用 CMake + `arm-none-eabi-g++`（C++20 `-O2 -g -gdwarf-5`），核心任务与数据结构如下：
- `App/RoboArm/roboArm.hpp`：在 `namespace ConceptArm` 下声明全局双臂核心对象 `extern LeftArm leftArm; extern RightArm rightArm;`；
- `App/RoboArm/ConceptArmCore.hpp` & `RoboArmType.h`：`ConceptArmCore` 内部持有：
  - `frame_.jointState.angle`（`std::array<units::angle::radian_t, 7>`，7 轴物理关节角）
  - `frame_.jointState.measuredTorque`（`std::array<units::torque::newton_meter_t, 7>`，标定后的实测力矩）
  - `dynamicsData_.modelTorque`（`std::array<units::torque::newton_meter_t, 7>`，RNEA 公共重力/科氏+摩擦前馈力矩）
  - `externalForceState_.residual.value`（扣除了动力学模型后的外力残差力矩）
- `App/src/thread.cpp`：高优先级实时线程 `RoboArmThread` 每 1 ms 推进一次双臂闭环：
  ```cpp
  if (!std::holds_alternative<std::monostate>(ConceptArm::leftArm.getStatus())) {
      ...
  } else ConceptArm::leftArm.tick();
  ```

### 第 1 步：一键配置项目与 SVD 自动拉取

1. 用 VS Code 打开机械臂固件工程，按 `Ctrl+Shift+P` 执行 **`Haltd: Configure Project`**；
2. 扩展识别工程中 `CMakeLists.txt` 的 MCU 定义，在选型列表中选定 **`STM32H723VG`**；
3. 自动扫描出工作区下编译好的 ARM 固件 `build/eng27Arm.elf` 并关联已有构建任务 `CMake: build`，将目标参数写入 `.haltd/project.yaml`（同时生成极简 `.vscode/launch.json`）：
   ```yaml
   # .haltd/project.yaml
   target:
     device: "STM32H723VG"
     family: stm32h7
     elf: "build/eng27Arm.elf"
     interface: SWD
     speed: 4000
     flash: changed
     runToMain: true
   build:
     command: "cmake --build build"
   ```
   ```jsonc
   // .vscode/launch.json
   {
     "version": "0.2.0",
     "configurations": [
       { "name": "Haltd: Build & Debug", "type": "haltd", "request": "launch", "preLaunchTask": "CMake: build" },
       { "name": "Haltd: Attach", "type": "haltd", "request": "attach" }
     ]
   }
   ```
4. 选定芯片同时，后台静默从 `Open-CMSIS-Pack/STM32H7xx_DFP` 拉取 `STM32H723.svd` 缓存到本地 `<cache_root>/svd/files/`，无需手工配置 `svd` 路径。

> **带宽小提示**：如果后续需要在 Timeline 同步以 **1 kHz** 采多路关节数据，建议把 `speed` 从 `4000` 提升至 **`8000`** 或 **`12000`**（依据板子排线信号完整性选择），可将每帧 HSS 带宽预算从 `150 B` 成倍提升至 `300–450 B`。

### 第 2 步：按需定制 `.haltd/project.yaml` 安全保护

在工程根目录新建 `.haltd/project.yaml`，确保打断点暂停调试时看门狗不会复位芯片，同时保留默认 1 kHz HSS 采样与 5 Hz Live Watch：

```yaml
target:
  family: stm32h7

debug:
  freezeOnHalt: [iwdg1, wwdg1]
  flashBreakpoints: auto
  maskInterruptsOnStep: true
  vectorCatch: true

sampling:
  hss:
    periodUs: 1000
  watchRateHz: 5
```

### 第 3 步：在 `App/src/thread.cpp` 免框选一键 Watch `ConceptArm::leftArm`

1. 若板子已经在上电自检或示教运行，在 Run and Debug 选择 **`Haltd: Attach`** 按 **`F5`** 无复位附着（或选择 **`Haltd: Build & Debug`** 烧录并从 `main` 开始运行）；
2. 打开 `App/src/thread.cpp`，找到 `RoboArmThread` 中的 `ConceptArm::leftArm.tick();` 一行；
3. **不要拖动框选**，直接把编辑器光标放在 `leftArm` 单词上按下 **`Ctrl+W`**：
   - 插件顺着左侧 `::` 链条与 `DocumentSymbol` 自动识别为 **`ConceptArm::leftArm`**；
   - 底部 **Live Watch** 面板自动亮出，出现根节点 `ConceptArm::leftArm`（也可点击右上角 **Pop out** 弹出到右侧分栏与源码并排观察）。
4. 在 Live Watch 中依次点击展开箭头 `▸`：
   - 展开 `ConceptArm::leftArm` → 即使 `frame_` 与 `dynamicsData_` 在 C++ 中是 `private` 成员，DWARF 依然完整展开；
   - 展开 `frame_` → `jointState` → `angle` 与 `measuredTorque`；
   - 展开 `dynamicsData_` → `modelTorque`；
   - 展开 `externalForceState_` → `residual` → `value`；
   - 内置 `std::array` 与 `units::unit_t` 美化规则自动生效，每一轴实时以 `0.5234 rad`、`1.842 N·m` 等物理单位刷新（数字跳变时以鲜红渐变高亮最新变化的关节）。

### 第 4 步：从 Live Watch 挑选重力补偿变量进 Timeline 采集与 CSV 导出

1. **按需挑选核心变量送入 Timeline**：
   由于重力补偿标定重点关注特定承重关节（如肩关节 `1` 号、肘关节 `3` 号）的姿态角、实测力矩与模型补偿力矩对照，在 Live Watch 中按住 `Ctrl` 点击选中以下节点（例如第 1、3 关节）：
   - `ConceptArm::leftArm.frame_.jointState.angle[1]`、`[3]`
   - `ConceptArm::leftArm.frame_.jointState.measuredTorque[1]`、`[3]`
   - `ConceptArm::leftArm.dynamicsData_.modelTorque[1]`、`[3]`
   - `ConceptArm::leftArm.externalForceState_.residual.value[1]`、`[3]`
   然后直接按 **`Ctrl+G`**，全部 8 路变量（仅占用 `32 B` 数据，4 MHz SWD 下即可全部稳跑在 1 kHz HSS，0 降级！）立即打开 **Timeline** 并自动挂载。
   - **分组整理**：在 Timeline 左侧把 `angle[1]/[3]` 拖入 `Joint Angles (rad)` 轨道，把 `measuredTorque`、`modelTorque` 与 `residual` 拖入同一 `Torque Compare (N·m)` 轨道直观对比贴合度；
   - 点击工具栏 **Presets** → **Save as New Preset…** 保存为 **`左臂重力补偿标定`**（写入 `.haltd/timeline-presets.json`，下次调试直接一键加载）。
2. **开启 1 kHz 采集并录制实验数据**：
   - 将工具栏 `Sample` 下拉框从 `Off` 切换为 **`1 kHz`**；
   - 点击工具栏 **`Record`** 按钮，手动拖动左臂缓慢遍历各典型姿态并短暂停留（此时可实时看到 `measuredTorque` 与 `modelTorque` 两条曲线几乎重合，残差波动范围清晰可见）；
   - 实验结束后点击停止录制，在弹出的完成横幅点击 **`Export CSV…`**，保持勾选 **Zero-Order Hold（零阶保持）** 与 `0.000 s` 相对时间起点，通过原生保存对话框保存为 `leftarm_gravity_comp.csv` 用于 Python/MATLAB 动力学参数辨识。
3. **快速迭代调参（`F6`）**：
   - 若发现某轴静态重力残差偏大，在 `App/RoboArm/UrdfRneaProfiles.hpp` 修改连杆质心/质量参数后直接按 **`F6`**（Build & Reload）：Haltd 编译新 ELF 并仅擦写变化的扇区，Live Watch 中的 `ConceptArm::leftArm` 展开树与 Timeline 的 8 路采样信号**自动重绑恢复**，立刻开始下一轮对比采样！

---

## 8. 命令行（CLI）、AI Skill 闭环工作流与常见问题

### 命令行（CLI）

`haltd` 二进制可脱离 VS Code 独立使用，也内置完整的结构化 `--json` 输出、统一退出码与守护进程复用能力。在包含 `.haltd/project.yaml` 的工作区（或其子目录）内，命令行参数缺省时按 **`CLI 参数 / HALTD_* 环境变量 > .haltd/local.yaml > .haltd/project.yaml > 默认兜底值 (STM32H723VG / SWD / 4000 kHz)`** 自动继承 `device`、`interface`、`speed`、`serial`、`dll` 与 `elf`，无需重复传参（CLI 完全不依赖 `.vscode/`）：

```bash
# 项目初始化、配置修改与离线 ELF 分析（无需连接探针）
haltd project init --device STM32H723VG --elf build/firmware.elf --json # 初始化 .haltd/project.yaml 与 .haltd/.gitignore
haltd project --json                                         # 读取 .haltd/project.yaml + local.yaml (+ 自动探测) 摘要
haltd project set --flash changed --speed 8000 --json        # 保注释局部更新 .haltd/project.yaml / local.yaml（支持 --patch-json）
haltd probe select --kind xrdap --selector usb:<SN> --json   # 校验并写入本机 .haltd/local.yaml 探针配置（支持 --auto / --dry-run）
haltd svd resolve STM32H723VG --json                         # 解析本机/缓存 SVD 路径及官方候选 URL
haltd svd fetch STM32H723VG --json                           # 下载并缓存官方 CMSIS-SVD 文件
haltd symbols --inspect g_pid --depth 2 --json               # 已配置 target.elf 时可省略 ELF 参数；或显式传入 firmware.elf
haltd symbols firmware.elf --lookup main                     # 查看 ELF 符号与缓存耗时
haltd symbols --sizes --top 15 --json                        # 统计 FLASH/RAM/CCM 段占用与体积最大符号

# 探针与在线读写控制（已配置 .haltd/project.yaml 时可免写 --device / --elf；并支持透明转发给活跃 daemon）
haltd info --fault --json                                    # 查看探针与目标状态；停机/异常时输出 HardFault 解码详情
haltd flash --json                                           # 增量烧录 target.elf（亦可显式传入 firmware.elf；--no-run 保持暂停）
haltd read g_state.speed --json                              # 不暂停读取变量、表达式或 *(T*)0xADDR
haltd write g_kp 0.45 --yes --json                           # 写内存（显式要求 --yes 或 HALTD_ALLOW_WRITE=1 安全门控）
haltd halt --json && haltd go --json && haltd reset --halt   # 通用运行控制与复位
haltd break-at main --locals --backtrace --json              # 设断点等待命中并抓局部/形参快照与调用栈
haltd wait-for "g_ready == 1" --timeout 5s --json
haltd assert "g_err == 0" --json                             # 断言失败稳定返回退出码 5
haltd capture --expr g_ref --expr g_pos --duration 3s --rate 500 --allow-partial --json # 省略 --out 时默认流式写入 .haltd/runs/capture-<ts>.csv
haltd record list --json                                     # 列出当前工程 .haltd/recordings/ 下的滚动缓冲与已保存录制
haltd record save --last 60s --json                          # 将最近 60s 滚动缓冲固化为 saved/*.hlrec
haltd record export rolling --csv run.csv --zoh --json       # 将 5 分钟滚动缓冲（或 latest / 保存文件名）直接导出为 CSV
haltd record prune --keep-days 7 --json                      # 清理过期已保存录制（可加 --include-rolling 清空滚动目录）
haltd export run.hlrec --csv run.csv --zoh --json            # 将 .hlrec 离线导出为 CSV
haltd rtt --channel 0 --duration 2s --json
haltd rpc eval.read '{"target":"uwTick"}' --json             # 向 daemon 发送任意 JSON-RPC（详见 docs/ws-protocol.md）
haltd devices --filter STM32H7 --json                        # 查询合并的器件目录、内核与 Flash/RAM 大小
haltd probe list --json                                      # 列出本地可用探针（不连接目标、不扫局域网）
haltd probe list --lan --timeout-ms 1500 --json              # 按需通过 mDNS 扫描局域网 XR-DAP（测试功能）
haltd probe xrdap wifi status --selector usb:<SN> --json     # 只读查询本地 XR-DAP Wi-Fi 状态（支持 usb:/serial:，不改配网）
haltd probe udev status --json                               # Linux：检查 USB udev 规则状态与权限受阻探针
sudo haltd probe udev install                                # Linux：安装 69-haltd.rules（覆盖 XR-DAP / CMSIS-DAP v2 / ST-Link）
```

常用全局选项：`--json`、`--port <port>`（默认 `47110`）、`--no-daemon`（禁止转发到活跃 daemon，探针被占用时直接返回退出码 `6`）、`--probe <kind>`、`--interface <swd|jtag>`、`--speed <khz>`、`--serial <selector>`（别名 `--selector`）、`--dll <path>`、`--log <filter>`，完整参数请执行 `haltd --help`。

| 退出码 | 含义 |
|---|---|
| `0` | 成功 |
| `1` | 参数错误或写安全门控未确认（缺少 `--yes` / `HALTD_ALLOW_WRITE=1`） |
| `2` | 未找到或无法连接 J-Link 探针 |
| `3` | 目标读写或烧录失败 |
| `4` | ELF / 符号解析错误 |
| `5` | 断言未通过（`assert` / `wait-for` 超时 / `analyze.py` 指标不达标） |
| `6` | 探针已被其他会话占用（`--no-daemon` 模式） |

> 调试时会拉起一个后台 `haltd` 服务进程持有探针（监听本机 `127.0.0.1:47110`，支持 WebSocket `/ws` 与 HTTP `POST /api/rpc`，协议详见 **[ws-protocol.md](ws-protocol.md)**）。VS Code 调试期间，`haltd` 一次性 CLI 默认透明将兼容操作（`read`/`write`/`halt`/`go`/`reset`/`capture`/`rtt`/`info --fault`/`flash`/`rpc` 等）转发给运行中的 daemon 共存调试。

### AI 闭环调试工作流（基于 Skill，零 MCP 依赖）

仓库内置纯命令行驱动的 Agent Skill（`skills/haltd/`），支持主流 AI 编码 Agent 及自定义目录安装，并内置版本号对齐检查与自动更新提示（不需要运行额外 MCP Server）：

```bash
haltd skill install --target claude             # 安装至 .claude/skills/haltd/
haltd skill install --target agents             # 安装至 .agents/skills/haltd/
# 更多主流 Agent 目标：codex | cursor | gemini | copilot | windsurf | opencode
# 如需安装到用户全局目录加 --global；如需任意自定义目录使用 --path <DIR>
haltd skill check --json                        # 校验已安装 Skill 版本是否与当前 haltd 一致
haltd skill update --all --json                 # 一键升级已安装的旧版 Skill
```

Skill 内置标准闭环流程、危险写操作安全规范、纯标准库采集/分析脚本：
1. **工程与符号检查**：通过 `haltd project --json` 识别芯片与编译命令（`.haltd/project.yaml` 已配置后后续命令免写 `--device`/`--elf`），离线编译后用 `haltd symbols [<elf>] --inspect` 与 `--sizes` 校验变量布局与内存变化；
2. **烧录与初始核查**：执行 `haltd flash --json` 与 `haltd break-at main --locals --json` 验证启动状态；
3. **脚本采集与量化断言**：使用随 Skill 安装的 `scripts/capture.py`（采集 `samples.csv` 与 `meta.json` 归档至 `.haltd/runs/<timestamp>/`）和 `scripts/analyze.py --spec verify.yaml`（纯 Python 标准库计算稳态误差、超调量、调节时间与范围断言，不达标返回退出码 `5`），实现「修改参数/代码 → 编译烧录 → 真实板卡采数分析 → 达标收敛」闭环。

### 常见问题

| 现象 | 处理建议 |
|---|---|
| 提示找不到 J-Link 库 | 确认已安装 SEGGER J-Link 驱动；绿色版或自定义路径请在 `.haltd/local.yaml` 设置 `probe.dll`（兼容 `target.dll`），或传 `--dll` / `HALTD_DLL` |
| 连不上目标板 | 先运行 `haltd info [--device <器件>]` 排查；检查 SWD 接线与供电，或适当降低 `speed` |
| `Ctrl+W` 没有反应或报错找不到外层符号 | 确认处于 Haltd 调试中且安装了 C/C++ 语言扩展（如 `clangd`）提供符号树；确认光标未放在函数返回值调用链（如 `fn().x`）上 |
| Peripherals 视图空或缺少 SVD | 执行 `Haltd: Fetch / Refresh Device SVD`；内网受限可设置 `haltd.svd.mirrorPrefix` 或在 `.haltd/project.yaml`（或 `.haltd/local.yaml` / `launch.json`）手动配置 `svd` |
| 断点显示灰色未绑定 | 确认 ELF 是当前源码编译且带 `-g`，或该行在优化后没有生成对应机器指令 |
| Timeline 没有波形数据 | 确认 `Sample` 采样率不是 `Off`、目标处于运行态，且变量为全局或静态变量 |
| 信号提示放不下 HSS | HSS 带宽与块数受探针硬件上限限制，可精选关键变量、提高 SWD `speed`、降低采样率，或改用 `auto`/`poll` |
| RTT 没有输出 | 确认固件启用了 RTT 且 ELF 中存在 `_SEGGER_RTT`（高速二进制建议开启 `SEGGER_RTT_MODE_NO_BLOCK_SKIP`） |
| Windows 烧录路径报错 | Windows 下 J-Link DLL 只接受系统当前代码页（`CP_ACP`）路径，避免路径包含当前代码页无法表示的字符 |
| 其他异常定位 | 执行命令面板 `Haltd: Collect Diagnostics` 复制脱敏诊断包，并查看输出面板 `Haltd`、缓存目录 `serve.log` 与调试控制台 |

### 已知限制与硬件验证情况

- **实测范围**：已在 **STM32F103C8**、**STM32G4 系列**、**STM32H723** + J-Link V9 下完成实际调试与验证；**STM32H74x/H75x** 配置已内置（参考 `RM0433`），但受限于手头硬件，尚未完成充分实机验证。其他 STM32 型号也能连接，但可能缺少内置 `DBGMCU` / 外设冻结配置。
- 芯片读保护解锁或 J-Link 固件升级时是否会弹出阻塞对话框尚未验证（后台模式下建议保持探针固件正常）。
- 如果使用 `runToMain: true` 但固件在进入 `main` 前就死循环，需要手动点暂停或停止来中断等待。
- **离线回放说明**：`.hlrec` 录制文件与每项目 5 分钟滚动目录 `.haltd/recordings/rolling/` 现已支持直接在 Timeline 网页端下拉切换离线回放，无探针时也可在 VS Code 执行 `Haltd: Open Timeline` 查看或用 `haltd record export` 导出 CSV。
