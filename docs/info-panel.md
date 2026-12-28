# Haltd 信息面板（配置与内存 Map 可视化）

> **中文** | [English](info-panel.en.md)

**Haltd 信息面板** 位于 VS Code 左侧活动栏的独立 **Haltd** 侧边栏中（也可按需拖拽到底部面板或右侧辅助栏，或通过命令 `Haltd: 打开工程与内存信息` 唤起）。该面板**不依赖活跃调试会话**：即使未连接探针，也可离线查看工程配置、芯片硬件信息与 ELF 内存分布。

---

## 1. 界面结构与设计思路

信息面板采用「顶栏总控 + 2 个主视图（概览 / 内存 Map）+ 渐进披露」布局，**没有传统表单的输入框与「保存」按钮**：

- **顶栏总控**：左侧切换 **概览** 与 **内存 Map**；中间展示守护进程与会话实时状态（点击展开浮层查看探针能力、`serve.log` 与复制诊断包）；右侧提供全部刷新、一键配置向导与打开 `.haltd/project.yaml` 快捷图标。
- **即改即写与撤销**：所有下拉与开关均做保注释局部写入，不会破坏你在 YAML 中手写的注释，并在顶栏弹出 3.5 秒轻提示（支持一键 **撤销**）。
- **团队与本机隔离**：
  - 探针选择（`probe.kind` / `probe.selector`）自动写入个人忽略的 **`.haltd/local.yaml`**；
  - 芯片、ELF、SWD 速率、烧录策略、调试开关与 `freezeOnHalt` 写入团队共享的 **`.haltd/project.yaml`**。

---

## 2. 概览视图（高频控制与摘要）

### 目标与调试控制
- **探针选择栏**：自动调用 `probe.list`（离线回落 `haltd probe list --json`）枚举本机 USB 探针；旁边提供 **USB 刷新** 图标与按需 **LAN 扫描** 图标；下拉底项支持唤起手动输入远程地址或自定义 DLL 向导。
- **芯片选择**：展示当前芯片型号与内核，点击唤起 `Haltd: 选择目标芯片`。
- **固件 ELF 选择**：自动列出工作区内检测到的 32-bit ARM `.elf`/`.axf` 产物并附构建时间，旁配一键 **Build & Reload** 图标。
- **SWD 速率与烧录策略**：提供常用频率档位下拉与 `变更时 / 每次 / 跳过` 分段切换。
- **核心调试开关**：`停在 main`、`单步屏蔽中断`、`Fault 捕获` 即点即写。

### 内存摘要与停机保护
- **存储区用量条**：展示核心存储区（如 `FLASH`、`DTCM`、`AXI-SRAM`）的已用字节、总容量、百分比及相对上次构建的 `±字节` 差值。点击任意存储区直接进入 **内存 Map** 并按该区域过滤。
- **停机冻结外设（`freezeOnHalt`）**：平时仅以单行显示已选外设标签；点击 **选择外设** 弹出符号表式过滤列表，按「看门狗 / 定时器 / 通信与时钟」自动分组并展示 `DBGMCU` 寄存器地址与位号，支持一键勾选全部看门狗或高级定时器。
- **芯片增强与 SVD 状态**：显示当前命中的 `devices/*.yaml` overlay 家族及 SVD 缓存状态；若未缓存，原地提供 **拉取 SVD** 按钮。

### 默认折叠区（按需展开）
- **芯片硬件存储区与 `postConnect`**：完整存储区地址表、`postConnect` 寄存器写入项及 Flash 算法列表。
- **生效配置覆盖溯源**：逐字段展示生效值及其来源（`project.yaml` / `local.yaml` / `auto` / `default`），便于排查配置覆盖问题。
- **守护进程能力与排障路径**：展示探针能力位、日志路径及一键复制脱敏诊断包。

---

## 3. 内存 Map 视图与计算方式

内存 Map 数据直接来自 **ELF Program Header（`PT_LOAD`）与 DWARF 编译单元**，不解析特定链接器的 `.map` 文件，因此在 GCC、Clang/LLD 下表现一致：

- **`.data` / `.ramfunc` 的 LMA 与 VMA 双计**：凡 `SHT_PROGBITS` 且装载地址（LMA，`p_paddr`）与运行地址（VMA，`p_vaddr`）不同的段，同时计入 Flash 装载区与 RAM 运行区。
- **`.bss` / `.noinit`**：`SHT_NOBITS` 段仅计入 RAM 运行区。
- **无匹配区域兜底**：落在芯片声明区间之外的段（如外部 QSPI Flash）自动归入 `Other (Flash)` / `Other (RAM)`，确保总字节守恒。
- **交互能力**：
  - **Treemap** 支持按 `目录 → 源文件 → 符号` 逐级下钻与面包屑返回；
  - 配套表格可在 **占用排行**、**变化最大**（相对上次构建的文件字节增量）与 **段列表** 之间切换；
  - 单击符号直接跳转到源码声明行，全局变量点击眼睛图标一键加入 **实时监视（Live Watch）**。

---

## 4. 对应的 CLI、RPC 与独立 WebUI（脱离 VS Code 独立可用）

信息面板的全部配置写入、探针校验、Pack 验证矩阵、SVD 解析拉取与内存 Map 均下沉在 Rust 内核（`project.patch`、`probe.select`、`pack.matrix`/`pack.validate`、`svd.resolve`/`svd.fetch`、`symbols.memoryMap`），CLI、AI Agent 与第三方 IDE 均可直接复用，也可在浏览器打开 `http://127.0.0.1:47210/info` 使用同一界面：

```bash
# 查看芯片存储区、Flash 算法与 DBGMCU overlay
haltd devices --describe STM32H723VG --json

# 查看 ELF PT_LOAD 内存 Map 与 DWARF 归属符号
haltd symbols build/app.elf --map --device STM32H723VG --json

# 查看或保注释局部修改工程配置与本机探针绑定
haltd project --json
haltd project set --device STM32H723VG --flash changed --json
haltd probe select --kind xrdap --selector usb:1A2B3C4D --json

# 解析或拉取缓存 CMSIS-SVD
haltd svd resolve STM32H723VG --json
haltd svd fetch STM32H723VG --json
```
