# HLREC v3 与离线 Bundle v1 格式规范

> **中文** | [English](hlrec-format.en.md)

Haltd v2 彻底退役旧版 HLREC v2 / `.hlidx` 滚动缓冲，采用统一的 **HLREC v3 不可变 Run 容器**（`crates/run`）与 **便携离线 Bundle v1**，同时服务于显式波形录制、故障证据链归档、无探针离线算子分析与跨机器复现。

所有定长整数与 IEEE-754 浮点数在容器层均为 **小端字节序（Little-Endian）**；原始分片一旦封存即不可修改，任何派生缓存或只读检查均不回写原 Run 目录。

---

## 1. Run 目录布局（`.haltd/runs/<run_id>/`）

```text
<run_dir>/
  run_manifest.json      # 原子 rename 写入的 O(1) Run 摘要与分片清单（version = 3）
  seg_000001.hlrec3      # 第 1 段不可变二进制分片（含 blake3 封存校验）
  seg_000002.hlrec3      # 第 2 段分片（按体积/样本阈值自动切段）
```

- 正常结束或显式 `run.stop` 后，写入器会对最后一段写入 `TAG_SEAL`（含 `contentBlake3`），并原子写入 `run_manifest.json`。
- **原始证据与派生隔离**：外部无探针数据源（`role: "source"`）可双路扇出写入活跃 `HLREC v3`（保留 `sourceSeq`、`TimeQuality`、`Missing`/`Invalid` 与原始字节）；实时/离线算子产出的 `role: "derived"` 轨绝不写入原始 `HLREC v3` 分片，仅存派生缓存或有界热内存。
- 若 `run_manifest.json` 缺失或损坏，读取器自动以严格只读方式回退扫描原始 `.hlrec3` 分片，并显式报告 `IncompleteReason::MissingIndex`，**绝不修改磁盘上的原文件**。
- 录制中途断电或进程异常退出时，末尾不完整帧会被安全丢弃并记录 `droppedTailBytes`，所有此前落盘的完整帧 100% 保留。

---

## 2. `.hlrec3` 分片文件结构（`crates/run/src/format.rs`）

### 2.1 20 字节文件头

| 偏移 | 长度 | 类型 / 值 | 说明 |
| --- | --- | --- | --- |
| `0` | `8` | `48 4C 52 45 43 00 33 0A` | ASCII 魔数 `HLREC\x003\n` |
| `8` | `4` | `u32` LE | `version = 3`（未来更高版本如 `v4` 明确报错 `UnknownVersion`） |
| `12` | `4` | `u32` LE | `required_features` 位掩码（当前支持 `0`；遇到未知必选位立即 fail-fast 拒绝） |
| `16` | `4` | `u32` LE | `optional_features` 位掩码（遇到未知可选位安全跳过并记录） |

### 2.2 帧信封与前向兼容规则

文件头之后紧跟连续帧，每帧布局为：`u8 tag` + `u8 flags` + `u32 payload_len (LE)` + `u8 payload[payload_len]`（单帧上限 `64 MiB`）：
- `flags & RECORD_FLAG_REQUIRED (0x01)`：未知必选 Tag 必须快速失败，不得静默忽略。
- 未置 `RECORD_FLAG_REQUIRED` 的未知 Tag（例如预留测试向量 Tag `6`）：按 `payload_len` 安全跳过并在只读报告中记录 `skippedOptionalTags`。

### 2.3 帧类型表

| `tag` | 常量 | 说明 |
| --- | --- | --- |
| `1` | `TAG_RUN_HEADER` | Run 元信息（`RunMetadata` JSON） |
| `2` | `TAG_SOURCE_DESC` | 通道描述（`SourceId`、名称、单位、`schemaRev`、`TimeQuality`） |
| `3` | `TAG_BATCH` | 原始采样批次（含 `sourceSeq`、`hostCaptureNs`、可选 `rawTick` 与精确 `f64` 位模式） |
| `4` | `TAG_BOUNDARY` | 生命周期边界事件（停机/恢复/复位/重载/断连/Pin 窗口） |
| `5` | `TAG_SEAL` | 分片封存校验（样本数、时间范围、修订号范围与 `contentBlake3`） |
| `6` | *(reserved)* | 故意留空的可选未知 Tag 兼容测试向量 |
| `7` | `TAG_RAW_RTT` | 原始 RTT 通道字节块 |
| `8` | `TAG_CLOCK_SEGMENT` | 时钟重锚段（`ClockSegment`，架构中立 `ClockDomain::TargetCycleCounter` 兼容旧别名 `targetCyccnt`） |
| `9` | `TAG_FAULT_CARD` | 架构中立故障诊断证据卡（`FaultCard`：`arch`、`u64` PC 栈帧与通用 `faultRegisters: BTreeMap<String, u64>`，兼容 Cortex-M 与未来 64 位 RISC-V） |
| `10` | `TAG_RESOLVED_PLAN` | 准入后的完整采集计划快照（`ResolvedPlan`） |
| `11` | `TAG_RTT_DESC` | RTT 通道描述（`RttChannelDesc`） |
| `12` | `TAG_BATCH_COMPRESSED` | 无损压缩采样批次（默认启用；高熵数据自动回退 `TAG_BATCH`，比特级无损） |

---

## 3. 离线 Bundle v1（`bundle_manifest.json`）

通过 `bundle.export` RPC 或 Timeline 面板中的 **Bundle / 兼容** 导出，将不可变 Run 打包为跨机器便携目录：

```text
<bundle_dir>/
  bundle_manifest.json   # version = 1, executesCode = false, 逐文件 blake3 清单与缺失资源声明
  segments/
    seg_000001.hlrec3
```

- `executesCode` 固定为 `false`：打开或校验 Bundle 永远不会执行任何脚本或二进制代码。
- 支持空缓存无板卡环境打开；校验每份文件的 `blake3` 摘要，并显式列出缺失资源（如 `MissingElf`、`MissingIndex`）。

---

## 4. CLI 离线检查、导出与算子分析

无需连接探针，直接使用 `haltd` CLI 操作任何 HLREC v3 Run 或 Bundle v1：

```bash
# 严格只读兼容检查与完整性校验（绝不修改原目录；exit 0=可读，非零=不可读）
haltd compat inspect .haltd/runs/<run_id> --json

# 导出为 CSV（支持 ZOH 零阶保持、通道过滤与绝对时间戳）
haltd export .haltd/runs/<run_id> --csv out.csv --zoh --json

# 离线 FFT 频谱、只读算子计算与双 Run 对比
haltd analyze fft .haltd/runs/<run_id> --series g_motor.iq --window hann --json
haltd analyze run-operator .haltd/runs/<run_id> --operator builtin:stats --json
haltd analyze diff .haltd/runs/<base> .haltd/runs/<target> --json

# 生成并验证 9 用例跨版本/损坏兼容语料库与冻结公共契约清单
haltd compat generate-corpus /tmp/haltd-corpus --json
haltd compat verify-matrix /tmp/haltd-corpus --markdown
haltd compat frozen-surface --json
```
