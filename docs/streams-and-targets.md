# 字节流与跨架构调试边界

## 当前实现

- [原始采集](../crates/rtt/src/raw_tap.rs)在 RTT 解码排队前分配偏移。生产端与历史各最多 512 块，解码器拥塞不会吞掉原始证据。原始环仍有容量限制，慢读者按偏移识别缺口。
- [ByteChunk](../crates/contracts/src/stream.rs) 统一块结构、时间质量和切片规则。[ByteStreams](../crates/server/src/runtime/streams.rs) 给 WS、分页 RPC 和实时算子提供独立游标。外部源重注册产生新代次，重置后第一帧带 RESET。JSON 分页支持十进制字符串，浏览器二进制路径用 bigint。
- [SessionController](../crates/server/src/controller.rs) 持有会话、停止序号、取消令牌和步进准入。DAP 与配对工作台在同一控制循环执行。协议适配、事件发送和部分控制处理仍在 DAP 模块中。
- [CoreArchitecture 与 Address](../crates/probe-api/src/core.rs) 要求后端显式声明架构，在窄化前检查地址运算与完整范围。会话要求 ARM32 ELF。非 ARM 模拟探针访问 CoreSight 会在 I/O 前被拒绝。寄存器选择器已归入 Cortex-M 模块，探针寄存器接口、栈展开和设备实现仍针对 ARM。RV32/RV64 只用于验证拒绝路径，尚无 RISC-V 硬件支持。

**未完成的边界**。通道命名空间仍保留 0–15 给 RTT，外部源从 16 起可注册。录波依旧使用 HLREC v3，RTT 拉取和外部登记源直接提交两条生产路径尚未合并。下文复审表记录重构前的问题，结构草案与验收目标包含后续工作。

## 1. 两条路径在哪里相交

```text
RTT 适配器 ──┐
UART 等源 ───┴→ 字节流入口 → 共享分块 → 独立游标 ─┬→ 录波 → 离线回放
                                                ├→ 文本、结构体、日志算子
                                                └→ WS / RPC 读取

DAP / 工作台 → 会话控制器 → ControlBroker → 引擎 → 探针 actor
                                             ├→ 内核架构策略
                                             └→ 代码快照 → 可选解码插件
```

两条路径通过目标身份、时钟和硬件所有权关联。RTT 读写仍通过现有探针 actor。UART 可以在没有调试会话时工作。反汇编按地址查询不可变快照，日志解析按字节偏移持续消费，两者的重试、缺口和状态语义不同。继续使用[反汇编提案](disassembly.md)的 decoder 处理快照，defmt、printf 等流式解析保留 operator。

## 2. 重构前的字节流问题与目标

现有 [raw tap](../crates/rtt/src/raw_tap.rs) 保留内置解析前的原始字节，并已与[外部通道](../crates/server/src/runtime/external_sources/bytes.rs)共用偏移读取算法。建议保留这一点，调整以下边界。

| 当前代码 | 影响与决策 |
| --- | --- |
| [RTT 采集](../crates/rtt/src/lib.rs) 的周期读取先 `try_enqueue_chunk`，消费端才在 `RawTapRing::push` 分配偏移 | 队列满只计块数，后续字节可能形成假连续。把偏移分配前移到成功采集且尚未入队时，按长度记录损失 |
| [WS](../crates/server/src/ws.rs)、[RPC](../crates/server/src/rpc/source_rpc.rs)、[实时算子](../crates/server/src/plugins/live_op/mod.rs)分别判断 `channel < 16` | 来源耦合到通道编号。RTT 0 和多个 UART 0 应同时存在。统一按注册得到的流 ID 查询 |
| 外部流允许显式偏移跳跃，实时算子只对本批首块检查缺口 | 同一批内也会断流。共用读取器逐块产生缺口事件，解析器不跨洞拼接 |
| 外部切片会清除读取起点标志，RTT 切片到 WS 却固定设置该标志 | 将实际采集边界存入共同的块结构。切去前缀时清除起点标志，不能把一次探针读取当成完整协议帧 |
| [RTT 录波](../crates/server/src/runtime/live_ingest.rs)从环拉取，外部源直接写入 [RawRttChunk](../crates/run/src/evidence.rs) | 统一录波输入和封存规则，不让外部源写入等待 UI 或算子。保留 source 原始证据与 operator 派生结果的隔离 |
| [协议](../crates/protocol/src/frames.rs)中时钟代次为 u32，服务端从 u64 强转。[WebUI](../webui/src/client.ts)把 u64 偏移转为 Number | 统一宽度或显式拒绝溢出。偏移、绝对纳秒和大地址在二进制侧保留整数，JS 用 bigint，JSON 用字符串。绘图仅转换相对时间差 |

### 2.1 一个入口，一种块，独立消费者

共享类型放在已有 [contracts](../crates/contracts/src/lib.rs)，环和游标算法从 RTT 移到独立的叶模块，避免 server、rtt、run 互相依赖。字段为设计草案，线协议与文件编码留给各自适配层。

```text
StreamDesc = {id, sourceId, localChannel, direction, kind, name, clock, capabilities}
StreamKey  = {id, generation}
Chunk      = {key, offset, hostCaptureNs, rawTick?, clockEpoch, quality, readStart, payload}
Cursor     = {key, nextOffset}
Event      = Data(Chunk) | Gap(range?, cause) | Reset(newKey) | End(finalOffset)
```

- **身份**。注册表分配运行时 ID，设备通道号只在源内部解释。工程配置通过稳定的来源名称、方向和本地通道绑定，避免保存临时 ID。重连或生产者重启递增 generation，旧游标不得直接套用。时钟校正只改变 clockEpoch。录波保存描述符与 Run 内映射，回放不依赖当前设备。
- **生产**。每条流单写，成功读到非空数据后先按长度预留半开区间，再非阻塞提交。外部显式偏移必须单调，采集前已在设备端发生且无法度量的丢失标为未知。将已分配水位与已提交水位分开，避免并发读者把仍在队列里的数据误判为丢失。
- **消费**。每个读者有独立游标。按共享不可变缓冲区和切片范围传递，限制每流、全局和单个消费者持有的字节数。读者落后只影响自身。区分生产端丢失、环覆盖、录波队列丢失和订阅者慢读，避免重复累计。Gap 或 Reset 后清除半行、UTF-8 残片、defmt 帧等解析状态。
- **封存**。在统一入口为原始录波分配独立有界队列，与热环共享缓冲区。开始时截取起点，停止时冻结各流终点，排空到终点或显式记录缺口。末尾没有下一块时也要报告损失。源提交成功、录波入队和持久化成功分别反馈。重启时先结束旧代次。落盘格式改为通用字节流描述与块，变更语义时显式升级版本，拒绝用新含义解释旧数据。
- **协议**。只保留一种原始字节订阅和一个 `ByteStream` 算子输入。清理 [RawRtt 与 ByteStream 双入口](../crates/operator/src/schema.rs)。终端文本与 ANSI 处理属于消费者。若保留单独终端帧，明确它是派生显示结果，不参与原始录波。版本协商失败时明确报错，不维持双写。
- **消息边界**。UART、RTT 是连续字节流。CAN 等具有独立帧 ID、标志和时间的来源应保留消息元数据，不能把几次读取边界冒充帧边界。等实际帧源接入再定义消息契约，当前不新增总线抽象。

**复现记录**。在提交 `1b81750` 上用临时 Rust 夹具直接组合现有 `Chunk`、`try_enqueue_chunk` 和 `RawTapRing`，把队列容量设为 1。先送 3 字节和 5 字节，消费一块，再送 2 字节并消费。实际丢弃计数为 1，环中两块起点为 0、3，终点为 5。该实验验证了队列满时的偏移语义，未测真机发生频率。

**验收样例**。当前实现中若仅内置解码队列丢失第二块，原始读者仍会收到完整的 10 字节。下面描述原始流自身丢失时的目标语义。接收长度依次为 3、5、2，第二块入队失败。读者应依次看到数据 `[0,3)`、缺口 `[3,8)` 和数据 `[8,10)`。若第二块之后直接停止，封存终点为 8，末尾缺口仍可见。将三段一次或分批送给 WS、录波和算子，缺口位置必须一致。再覆盖游标从块内开始、读者慢于环、同号不同源、重启归零与超过 2^53 的偏移。

### 2.2 写入与授权

[RTT 下行](../crates/server/src/dap/operator.rs)统一为配对 WS 的 `stream.send`，已移除自定义 DAP 写入和旧的文本发送 RPC。载荷为字节数组或 Base64，单次 1–4096 字节，文本编码和换行留在 UI。调用方检查 `written`，短写和结果不明时禁止自动重试。

会话拥有的 RTT 下行仍走已配对的所有者授权、代次校验和硬件仲裁。外部发送端由注册者明确声明并授权，接收权限不推导出发送权限。离线回放、只读算子和 decoder 没有发送权。没有外部发送后端时只启用 RTT，无需为统一 API 提前实现 UART 写入。

## 3. 核心调试层

目前 [ProbeBackend](../crates/probe-api/src/lib.rs) 已将厂商驱动、能力和可选硬件服务分开，[ProbeActor](../crates/probe-api/src/actor.rs) 串行持有探针。架构依赖仍穿过了公共类型。**先验证第二种 32 位寄存器模型，再验证宽地址**，能分别暴露 ARM 依赖和地址截断。

| 现场 | 建议切口 |
| --- | --- |
| `TargetInfo.cpuid`、[目标选择](../crates/targets/src/lib.rs)、[probe-rs](../crates/probe-probers/src/lib.rs) 连接、[重载校验](../crates/engine/src/session/reload.rs) | 区分板级目标、选中核、架构和可选身份凭据。连接前按明确的目标描述选择驱动策略，连接后核对可取得的身份。未知架构直接报不支持，禁止先探测 Cortex-M 系统地址 |
| `Reg::PC = R(15)`、[寄存器名称](../crates/engine/src/session/memory.rs)与[变量分组](../crates/engine/src/session/variables.rs) | 用寄存器描述表统一 ID、位宽、名称、角色、组、可写性和可选 DWARF 映射。公共层按 PC、SP 等语义查找。缺失角色显式返回不可用 |
| [执行控制](../crates/engine/src/session/execution.rs)与[单步](../crates/engine/src/step.rs)直连 FPB、DWT、异常返回和中断掩码 | 控制器只管理操作生命周期。资源机制由当前核策略选择。厂商原生断点、Cortex-M FPB、未来的 RISC-V trigger 或不支持，均需明确绑定。缺少厂商 hook 不能默认选择 FPB |
| [符号库](../crates/symbols/src/db.rs)中固定地址宽度 4、小端和 u32，[栈展开](../crates/symbols/src/unwind.rs)内含 Thumb 和异常栈布局 | ELF 类别、字节序、DWARF 单元地址大小与目标配置交叉校验。共享符号、行表和通用 CFI。寄存器恢复、异常帧与缺失 CFI 的回退按架构及 ABI 提供 |
| [会话](../crates/engine/src/session/mod.rs)将 `0xFFF0_0000` 以上用作合成位置 | 用带类型的位置区分真实内存、寄存器、立即值和宿主临时数据。只有真实目标地址可生成内存引用，不占用目标地址区间 |
| [采样计划](../crates/sampler/src/planner.rs)、[RTT 配置](../crates/rtt/src/config.rs)、Flash、变量求值、观察点与协议仍有 u32 地址 | 修改公共地址契约时一并追踪所有消费者。先在窄后端边界做有检查的转换，拒绝超宽请求，避免静默截断 |

### 3.1 稳定的最小契约

```text
TargetDesc  = {device, memoryRegions, cores[]}
CoreDesc    = {coreId, arch, isaFeatures, addressBits, endian, registerSet, capabilities}
ImageAbi    = {machine, pointerBits, endian, callingConvention}
RegisterDef = {id, name, bits, roles, group, writable, dwarfNumber?}
Location    = Memory(Address) | Register(RegId) | Immediate(bytes) | HostValue(handle)
```

- `Address` 以 u64 承载，按目标有效位宽检查范围、加减和末地址。寄存器值按描述符决定长度，优先批量读入调用方缓冲区，避免每次读一个寄存器就分配。寄存器宽度、指针宽度、地址宽度、访问粒度分开。不要把通道号、计数和调试寄存器的 32 位数据机械扩大。
- 一个调试会话先选一个核，核 ID 与 RTOS 任务、DAP threadId 分开。复用现有 [SessionStamp 与 StopId](../crates/contracts/src/identity.rs)，由共享控制器产生，DAP 句柄表只引用。架构事实由目标描述给出，实际可用功能取目标、探针和当前状态的交集。新增陌生能力默认禁用。
- 硬件控制逻辑作为受信任的 Rust 模块随构建选择。先把已有 ARM 专用逻辑归入 Cortex-M 模块，静态分派即可。公共契约只放值类型，硬件操作留在 probe-api，执行策略留在 engine，ABI 与栈恢复留在 symbols。避免让符号库依赖调试器或用一个大 trait 包揽全部功能。外部 decoder 无权提供控制决策。
- 调试模块的传输与寄存器访问归具体后端。芯片内存图、复位接线、Flash 算法和外设归目标描述或设备支持。RTOS 任务栈由操作系统及移植层决定。RTT 是可选传输能力，不能从架构名推断是否可用。无运行中读取能力时明确降级为暂停读取。

### 3.2 用 RISC-V 检查设计

1. 模拟 RV32I，PC 独立于整数寄存器。按标准 ABI 验证 x1/ra、x2/sp、只读 x0 及 DWARF 号映射。不能继承 Thumb 地址去位规则。调用判定依据指令和 ABI，不能把所有 JAL/JALR 都视为普通调用。见 [RV32I](https://docs.riscv.org/reference/isa/v20260120/unpriv/rv32.html) 与 [RISC-V ABI](https://riscv-non-isa.github.io/riscv-elf-psabi-doc/)。
2. 加入 [C 扩展](https://docs.riscv.org/reference/isa/v20260120/unpriv/c-st-ext.html)的混合 16/32 位夹具。验证同一架构不同扩展配置下的地址对齐、断点位置、指令边界和翻页。未识别长度时返回不可用，不在公共层写死 Thumb 或固定四字节。
3. 用 mock 记录连接、暂停、步进、重载、断点资源耗尽与异常访问。非 ARM 目标上不得出现架构探测引起的 CPUID、DHCSR、FPB、DWT 或其他 CoreSight 操作。停止原因保留架构原始字段。将来按 [RISC-V Debug 规范](https://docs.riscv.org/reference/debug/index.html) 与实际探针能力验证 hart 控制及触发器。
4. 用 `0x1_0000_0004` 做宽地址往返，覆盖符号、DAP、WS、插件和录波。32 位后端必须在 I/O 前拒绝，不能误读地址 4。此项只能证明边界行为，不能宣称支持 RV64。

## 4. 推荐落地顺序

1. **先修可验证的数据问题**。RTT 偏移前移、批内与末尾缺口、切片边界和整数精度。先建失败夹具，再改生产和消费端。
2. **统一字节流**。引入流身份和共同块，合并订阅、算子、录波与读写路由。删除按编号推断来源的分支。保留已有配额、信任和原始证据约束。
3. **提取会话与 Cortex-M 边界**。先让当前三类探针的行为回归，再用非 ARM mock 验证无隐式访问。与反汇编共用同一份核描述、停止标识和地址类型。
4. **按真实需求接入 RISC-V**。选定板卡和探针后再实现调试模块、触发器、异常、Flash、RTOS 移植以及硬件验证。本轮不新增驱动、不要求所有目标支持多核并行调试。

## 5. 统一录波生产路径的实施方案

本节是下一阶段设计。先统一 RTT 和外部原始字节的生产、封存及丢失语义。标量采样保持自己的时间与序号模型，最后共用同一个 Run 生命周期和写入线程。

### 5.1 为什么优先改生产端

- [live_ingest](../crates/server/src/runtime/live_ingest.rs) 当前轮询 RTT 环，停止时在工作线程采集 tail。环覆盖会影响录波，最后一个读取周期也可能越过用户点击停止的时刻。
- [外部字节入口](../crates/server/src/runtime/external_sources/bytes.rs) 在更新热环后直接调用 [RunService](../crates/server/src/runtime/runs.rs)。并发推送可能按顺序分配偏移却逆序进入录波。停止时取走 active 与手上已有 engine 引用的追加者之间也需要统一截止规则。
- [append_rtt_chunk](../crates/run/src/engine/evidence_ops.rs) 预算不足时可计入 dropped 并返回成功。因此以 `.is_ok()` 计算的 `runPersisted` 不能证明已经写盘。[恢复逻辑](../crates/run/src/reopen.rs) 仅看相邻块无法还原开头、末尾或整段缺失。

### 5.2 一个生产入口，一个写入者

```text
RTT 采集 / 外部 source.pushBytes / 二进制上传
  → 每流分配单调偏移，生成不可变 ByteChunk
    ├→ 热环 → WS、算子、控制台各自读取
    └→ 当前 Run 的有界队列 → LiveRunIngestor → RunEngine → 分段文件
```

- 在已有 contracts 中保留值类型。抽出一个只依赖 contracts 的轻量流生产组件，放在 RTT 和 server 均可用的叶层。生产端调用一次 publish，热环和录波共享同一份不可变载荷。录波不经过内置解析队列，不依赖热环容量。派生源没有录波入口。
- 以来源、物理通道和注册代次识别生产者，Run 内分配独立 streamId，持久化对应关系。注册、停止和重注册按同一流顺序处理。外部推送在原有每流顺序保护下完成偏移和非阻塞入队，避免锁释放后乱序。RTT 由探针线程单写，禁止在该线程等待锁、磁盘或队列空位。
- 复用现有 LiveRunIngestor，作为实时数据唯一写入者。流内 FIFO，每流限块数与字节数，再加 Run 总字节上限，轮转消费防止一个高速源饿死其他源。队列满立即释放本次预留，推进采集水位并记录拒收字节。按下一个有效偏移或终点计算缺口，拒收计数只作原因统计，不能再叠加为第二次损失。
- 第一阶段删除 RTT 轮询游标、外部逐块注册和直接写 engine 的分支。第二阶段将原生标量的 TSDB 游标及外部标量批次归到同一个写入线程，保留 SampleBatch 的 sourceSeq、时间质量与缺样统计。手动导入和离线回放不冒充实时生产者。

### 5.3 开始、停止与故障

1. Start 在每个生产者的串行边界安装 Run 入口，记录已发布尾部为 start。Run 期间新注册的源从自身注册起点计算。由生产者确认起点后才报告已启动，避免先读 tail 再挂接的空隙。
2. Stop 先关闭本次 Run 的新源登记，对每流在同一串行边界摘除入口，记录独占终点 end。RTT 使用 actor 顺序命令，外部源使用发布时同一临界区。关闭通知与终点放在独立控制状态，数据队列满也能关闭。每个生产者确认后，老队列只出不进，旧引用不得投到新 Run。断连时从该生产者最后确认的水位结算，设备侧未知损失保留未知。
3. 写入线程排空旧队列，按 `[start,end)` 校验连续性。记录首段、中段、尾段和全丢区间，显式区分写入失败与采集缺口。每一代均满足 `end - start = 已保存字节 + 已知缺失字节`，未知设备侧丢失单列。完成 flush 和 seal 后才能报告持久化成功。超时、磁盘满或 I/O 错误保留未完成状态，不虚报完整。
4. 将推送响应改为 `bytesAccepted` 和 `recording: inactive | queued | dropped`，最终写入数以封存结果为准。记录流描述、起点和终点、明确的字节缺口区间与原因，恢复时按区间去重。若改变磁盘语义，升级格式版本并同步修改读取器、导出和算子，不能让旧版 v3 读者误解新数据。

**决定迁移是否完成的测试**。同一组 3、5、2 字节分别经过 RTT、外部 JSON 和二进制输入，注入队列满、热环覆盖、Stop 竞争、同号重注册与磁盘满。仅解码拥塞时录波应保留 10 字节。若录波拒收第二块，重开后只缺 `[3,8)`。在第二块后立即停止时也要保留这个尾缺口。补测空流、全丢、来源切换、派生隔离和长期压测的内存上界。
