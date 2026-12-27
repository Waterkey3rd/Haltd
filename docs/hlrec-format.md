# HLREC v2 / HLIDX v2 二进制录制格式规范

> **中文** | [English](hlrec-format.en.md)

Haltd 从 v2 起采用统一的 **`HLREC\x002\n`** 录制容器与伴生 **`HLIDX\x002\n`** 双层索引格式，同时服务于：

- **后台 5 分钟滚动保护缓冲**（`.haltd/recordings/rolling/`）
- **单文件归档录制**（`*.hlrec` + 同目录伴生 `*.hlidx`）
- **多段超长录制目录**（`manifest.json` + `seg_NNNNNN_<unix_secs>.hlrec` / `.hlidx`，默认每段 256 MB 压缩体积或 `10⁸` 采样点，可流畅回放百 GB ～ TB 级波形）

所有定长整数与 IEEE-754 浮点数在容器层均为 **小端字节序（Little-Endian）**；压缩块内部位流为 **MSB-first（大端位序）**。

---

## 1. 目录布局与分片清单（`manifest.json`）

### 1.1 单文件录制

```text
capture.hlrec      # 数据主体（HLREC\x002\n）
capture.hlidx      # 封存后的双层索引（可选；缺失时自动按帧重建）
```

### 1.2 多段录制目录（滚动缓冲 / 显式分段录制）

```text
<recording_dir>/
  manifest.json                  # 分片清单（version = 2，原子 rename 更新）
  seg_000001_1735260000.hlrec    # 第 1 段数据
  seg_000001_1735260000.hlidx    # 第 1 段索引
  seg_000002_1735260600.hlrec    # 第 2 段数据
  seg_000002_1735260600.hlidx    # 第 2 段索引
```

`manifest.json`（UTF-8 JSON，`camelCase`）：

```json
{
  "version": 2,
  "sessionId": "1735260000000000000",
  "status": "sealed",
  "activeSeq": 2,
  "retentionSecs": 0,
  "maxSizeBytes": 0,
  "device": "STM32H723VG",
  "elf": "build/app.elf",
  "workspace": "/path/to/project",
  "segments": [
    {
      "seq": 1,
      "file": "seg_000001_1735260000.hlrec",
      "startedUnixNs": 1735260000000000000,
      "tMinNs": 1000000,
      "tMaxNs": 60000000000,
      "samples": 960000,
      "bytes": 4123456,
      "status": "sealed"
    }
  ]
}
```

- `retentionSecs = 0` 且 `maxSizeBytes = 0` 表示无滚动裁剪的显式归档录制；滚动缓冲默认 `retentionSecs = 300`、`maxSizeBytes = 536870912`（512 MiB）。
- 每个分片受双重上限保护：压缩字节上限（默认 256 MiB）与单段采样点上限（`100_000_000`，防止 `.hlidx` 中 `u32` 计数溢出）。

---

## 2. `.hlrec` v2 文件结构

### 2.1 文件头（8 字节）

| 偏移 | 长度 | 值（十六进制） | 说明 |
| --- | --- | --- | --- |
| `0` | `8` | `48 4C 52 45 43 00 32 0A` | ASCII `HLREC\x002\n` |

> **版本约束**：v2 读取器只接受 `HLREC\x002\n`，拒绝旧版 `HLREC\x001\n` 与 `JLREC\x001\n`。

### 2.2 帧信封（Frame Envelope）

文件头之后紧跟连续帧，每帧布局为：

| 偏移 | 长度 | 类型 | 说明 |
| --- | --- | --- | --- |
| `0` | `1` | `u8` | `tag`（帧类型） |
| `1` | `4` | `u32` LE | `payload_len`（负载字节数） |
| `5` | `payload_len` | `u8[]` | `payload`（帧负载） |

### 2.3 帧类型表

| `tag` | 常量 | 负载编码 | 说明 |
| --- | --- | --- | --- |
| `1` | `TAG_SERIES` | UTF-8 JSON | 通道注册（支持录制中途动态新增通道） |
| `2` | `TAG_SAMPLES` | 二进制 | 单个通道的一批采样点（Raw SoA 或 DoD+Gorilla） |
| `3` | `TAG_EVENT` | UTF-8 JSON | 目标事件（Halted / Resumed / Reset / Reload / SamplingChanged / Fault / Disconnected） |
| `4` | `TAG_SESSION_META` | UTF-8 JSON | 会话元信息（文件首帧） |
| `5` | `TAG_CHECKPOINT` | UTF-8 JSON | 封存校验点（文件尾帧） |

#### JSON 帧 Schema

- **`TAG_SESSION_META (4)`**：
  ```json
  {
    "version": 2,
    "workspace": "/path/to/ws",
    "device": "STM32H723VG",
    "elf": "/path/to/fw.elf",
    "originUnixNs": 1735260000000000000,
    "rateHz": 1000,
    "segmentSeq": 1,
    "status": "active"
  }
  ```
- **`TAG_SERIES (1)`**：
  ```json
  { "id": 1, "name": "g_motor.iq", "group": "FOC", "color": "#4dabf7" }
  ```
- **`TAG_EVENT (3)`**：
  ```json
  { "seq": 1, "t": 123456789, "kind": "Halted", "detail": { "reason": "bp" } }
  ```
- **`TAG_CHECKPOINT (5)`**：
  ```json
  { "samples": 120000, "tMinNs": 1000000, "tMaxNs": 120000000000 }
  ```

---

## 3. `TAG_SAMPLES (2)` 采样帧编码

每条 `TAG_SAMPLES` 负载前 12 字节为固定头：

| 偏移 | 长度 | 类型 | 说明 |
| --- | --- | --- | --- |
| `0` | `4` | `u32` LE | `series_id` |
| `4` | `4` | `u32` LE | `count`（样本数 `N`） |
| `8` | `1` | `u8` | `codec`（`0` = Raw SoA，`1` = DoD + Gorilla） |
| `9` | `3` | `u8[3]` | `reserved`（固定写 `0, 0, 0`） |
| `12` | `payload_len - 12` | `u8[]` | 编码体 `body` |

写入器按块自动决策：仅当压缩后的 `body` 严格小于 `N * 16` 字节时采用 `codec = 1`，否则自动回退为 `codec = 0`（Raw SoA），保证高熵随机信号永不膨胀。

### 3.1 `codec = 0`：Raw SoA（零拷贝直读）

`body` 长度严格等于 `N * 16` 字节，按 Struct-of-Arrays 连续排布：

| 偏移（相对 `body`） | 长度 | 类型 | 说明 |
| --- | --- | --- | --- |
| `0` | `N * 8` | `i64[N]` LE | 时间戳数组（单位：纳秒 `ns`） |
| `N * 8` | `N * 8` | `f64[N]` LE | IEEE-754 双精度采样值数组 |

Python / NumPy 可对 `mmap` 切片直接 `np.frombuffer(view, dtype="<i8", count=N)` 零拷贝映射。

### 3.2 `codec = 1`：Delta-of-Delta + Gorilla XOR（无损、比特精确）

`body` 为单个连续 **MSB-first** 位流（末尾不足 8 位以 0 填充；时间戳流与数值流之间**无字节对齐填充**）：

1. **时间戳流（`N` 个 `i64`，64 位补码回绕加减）**：
   - `t[0]`：64 位原始有符号整数。
   - 若 `N >= 2`：`dt = t[1].wrapping_sub(t[0])`，写 64 位原始有符号整数。
   - 对 `i = 2 .. N-1`，令 `dod = (t[i] - t[i-1]) - prev_dt`（64 位回绕）：

     | 前缀位 | 后续位数 | 有符号补码范围 |
     | --- | --- | --- |
     | `0` | `0` | `dod == 0` |
     | `10` | `7` | `[-64, 63]` |
     | `110` | `9` | `[-256, 255]` |
     | `1110` | `12` | `[-2048, 2047]` |
     | `11110` | `18` | `[-131072, 131071]` |
     | `11111` | `64` | 任意 64 位 `i64` |

2. **采样值流（`N` 个 IEEE-754 `f64` 位模式，完整保留 `-0.0`、Subnormal、Inf 与自定义 NaN payload）**：
   - `v[0]`：64 位原始位模式 `prev_bits = v[0].to_bits()`。
   - 对 `i = 1 .. N-1`，令 `xor = v[i].to_bits() ^ prev_bits`：
     - `xor == 0`：写 1 位 `0`（复用 `prev_bits`）。
     - `xor != 0`：写 1 位 `1`，再看当前有效位窗口 `(leading = min(clz(xor), 31), trailing = ctz(xor))`：
       - 若此前已建立窗口且 `leading >= prev_leading && trailing >= prev_trailing`：
         写 `0`，紧跟 `len = 64 - prev_leading - prev_trailing` 位 `(xor >> prev_trailing)`。
       - 否则建立新窗口：
         写 `1` + 5 位 `leading`（`0..=31`）+ 6 位 `len - 1`（故 `len = 1..=64`，须满足 `leading + len <= 64`）+ `len` 位 `(xor >> trailing)`，更新 `prev_leading = leading`、`prev_trailing = 64 - leading - len`。

---

## 4. `.hlidx` v2 伴生索引格式

录制期间同步追加 `.hlidx.journal`，封存时原子 `rename` 生成连续定长数组的 `.hlidx` 文件，实现 **2 次随机读（Header + Footer + JSON Directory）< 50 ms 秒开百 GB 文件**，并支持 `mmap` 零拷贝访问摘要金字塔。

### 4.1 整体布局

```text
+---------------------------------------------------+  offset 0
| Header (32 B): "HLIDX\x002\n", version, spans     |
+---------------------------------------------------+  offset 32
| Series 0: FrameEntry[] | L0Node[] | L1[] | L2[].. |
| Series 1: FrameEntry[] | L0Node[] | L1[] | L2[].. |
| ...                                               |
+---------------------------------------------------+  offset = dir_offset
| IndexDirectory (UTF-8 JSON, dir_len bytes)        |
+---------------------------------------------------+  file_len - 24
| Footer (24 B): dir_offset, dir_len, "IDX2END\n"   |
+---------------------------------------------------+  file_len
```

### 4.2 32 字节文件头

| 偏移 | 长度 | 类型 | 说明 |
| --- | --- | --- | --- |
| `0` | `8` | `u8[8]` | 魔数 `HLIDX\x002\n`（`48 4C 49 44 58 00 32 0A`） |
| `8` | `4` | `u32` LE | `version = 2` |
| `12` | `4` | `u32` LE | `flags = 1`（已封存标记） |
| `16` | `4` | `u32` LE | `l0_span`（默认 `64` 点/节点） |
| `20` | `4` | `u32` LE | `l1_span`（默认 `1024` 点/节点） |
| `24` | `4` | `u32` LE | `fanout`（默认 `16`，`L2 = 16384`，`L3 = 262144` …） |
| `28` | `4` | `u32` LE | `reserved = 0` |

### 4.3 24 字节文件尾（Footer）

| 偏移（相对尾首） | 长度 | 类型 | 说明 |
| --- | --- | --- | --- |
| `0` | `8` | `u64` LE | `dir_offset`（JSON 目录起始偏移） |
| `8` | `8` | `u64` LE | `dir_len`（JSON 目录字节长度，须满足 `dir_offset + dir_len == file_len - 24`） |
| `16` | `8` | `u8[8]` | 尾魔数 `IDX2END\n`（`49 44 58 32 45 4E 44 0A`） |

### 4.4 定长索引记录（全部 Little-Endian，可直接 `mmap` 结构化读取）

#### `FrameEntry`（32 字节）— 帧级随机定位表

| 偏移 | 长度 | 类型 | 说明 |
| --- | --- | --- | --- |
| `0` | `8` | `u64` | `first_index`（该帧首样本在本通道内的全局序号） |
| `8` | `8` | `i64` | `t_first_ns`（帧内首样本时间戳，单调递增，可二分查找） |
| `16` | `8` | `u64` | `file_offset`（对应 `.hlrec` 中该 `TAG_SAMPLES` 帧信封起始字节偏移） |
| `24` | `4` | `u32` | `sample_count`（帧内样本数） |
| `28` | `4` | `u32` | `frame_bytes`（含 5 字节信封的总帧长，单次 `pread` 即可读完） |

#### `L0Node`（16 字节）— 64 点快速包络块

| 偏移 | 长度 | 类型 | 说明 |
| --- | --- | --- | --- |
| `0` | `8` | `i64` | `t_first_ns` |
| `8` | `4` | `f32` | `min`（向负无穷保守舍入的 `f32` 下界） |
| `12` | `4` | `f32` | `max`（向正无穷保守舍入的 `f32` 上界） |

#### `SummaryNode`（64 字节，Cache Line 对齐）— `L1` / `L2` / … 统计与 Zone Map 剪枝块

| 偏移 | 长度 | 类型 | 说明 |
| --- | --- | --- | --- |
| `0` | `8` | `i64` | `t_first_ns` |
| `8` | `8` | `f64` | `min` |
| `16` | `8` | `f64` | `max` |
| `24` | `8` | `f64` | `mean`（Welford 均值） |
| `32` | `8` | `f64` | `m2`（Welford 平方离差和，可用 Chan 并行公式无损合并求任意区间方差/标准差/RMS） |
| `40` | `4` | `u32` | `bit_or`（块内所有有效 32 位整数值的按位或） |
| `44` | `4` | `u32` | `bit_and`（块内所有有效 32 位整数值的按位与） |
| `48` | `4` | `f32` | `max_abs_dv`（相邻采样最大 `|Δv|`） |
| `52` | `4` | `u32` | `max_dt_us`（相邻采样最大间隔，微秒） |
| `56` | `4` | `u32` | `count`（块内有效样本数） |
| `60` | `4` | `u32` | `flags`：bit0 `HAS_NAN`、bit1 `BITS_VALID`、bit2 `CROSSES_HALT`、bit3 `PARTIAL` |

---

## 5. 崩溃恢复与截断容忍

若录制期间断电或进程异常退出：

- `.hlrec` 中最后一个不完整帧（剩余字节不足 5 字节头或不足 `payload_len`）会被安全丢弃并记录 `droppedTailBytes`，已落盘的完整帧 100% 保留。
- 伴生 `.hlidx` 若缺失、未封存或 `hlrecBytes` 与当前 `.hlrec` 实际长度不符，读取器会回退到直接扫描 `.hlrec`（`haltd` 服务端与 `ReplayStore` 会自动重建 `.hlidx`）。

---

## 6. Python 零拷贝读取示例

仓库自带零外部依赖（可选 NumPy 加速）读取脚本 [`scripts/hlrec_reader.py`](../scripts/hlrec_reader.py)：

```python
from scripts.hlrec_reader import HlrecReader

# 支持单文件 .hlrec 与多段录制目录（manifest.json）
with HlrecReader("capture.hlrec") as rec:
    print("Series:", [s.name for s in rec.series])
    print("Events:", len(rec.events))

    # 读取完整通道（返回 NumPy int64 / float64 数组；无 NumPy 时返回 array/list）
    t_ns, val = rec.read_series("g_motor.iq")

    # 利用 .hlidx 二分定位，仅解码目标时间窗重叠的帧（百 GB 文件毫秒级切片）
    t_win, v_win = rec.read_series("g_motor.iq", t0_ns=1_000_000_000, t1_ns=2_000_000_000)

    # 直接零拷贝 mmap 访问 64B SummaryNode 金字塔（无需解压 .hlrec）
    nodes = rec.summary_nodes("g_motor.iq", level=0)  # L1: 1024 点/块
    print(nodes["min"].min(), nodes["max"].max(), nodes["mean"][:5])
```

CLI 快捷检查：

```bash
python3 scripts/hlrec_reader.py info capture.hlrec
python3 scripts/hlrec_reader.py summary capture.hlrec --series g_motor.iq --level 0
python3 scripts/hlrec_reader.py dump capture.hlrec --series g_motor.iq --limit 20
```
