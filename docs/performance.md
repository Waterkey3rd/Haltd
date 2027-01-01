# 性能与回归 / Performance and regression

性能是 Haltd 的设计约束。对照同一主机、构建 profile、固件、输入速率、客户端负载、磁盘和测量窗口。报告实际吞吐，同时记录 CPU、内存和控制延迟。采集缺失、记录丢弃和订阅跳过各自计数。

## 无板测试 / Probe-free checks

在仓库根目录，先用 `npm --prefix webui ci` 和 `npm --prefix webui run build` 构建内嵌页面，再按需跑以下场景。需要 Linux、Python 3.11+ 和 GNU time。运行器使用自己的 loopback 端口、守护进程和符号缓存。

```sh
cargo build --release --locked -p haltd
python3 scripts/verify.py run --name offline --timeout 90 -- \
  python3 scripts/haltd-workload.py offline --seconds 15 --idle-seconds 5

python3 scripts/verify.py run --name offline-fft --timeout 90 -- \
  python3 scripts/haltd-workload.py offline --seconds 15 --idle-seconds 5 --spectrum
```

- 默认给守护进程注入 10 路 × 1 kHz 的确定性 50 Hz 正弦，测空闲与采集落盘阶段，再用离线 CLI 验证封存、只读和总点数。可设置 `--series`、`--rate` 和时长。记录 `pacingOverruns`，避免把发送端跟不上误读成目标已完成满负载测量。
- `--spectrum` 在同一进程上按窗口请求频谱并检查主频。可加 `--elf path/to/firmware.elf`，在空索引缓存和同一次索引命中时各跑一次符号查询。冷指 Haltd 索引缓存，操作系统页缓存可能已热。
- CPU 以单逻辑核为 100%，支持多线程超过 100%。守护进程记均值和约一秒窗口峰值，另记 RSS 采样峰值、结束值、高水位和阶段增量。比较稳态内存时，将时长拉到热环填满后，并检查后段时间序列。CLI 子阶段由 GNU time 计量，极短操作可能低于计时精度。
- 测量范围包含守护进程及其线程。注入脚本、浏览器、IDE 和插件子进程的资源占用需要独立报告。默认短场景适合完整性和轻量冒烟，长稳与前端开销另测。

CI 用 debug 构建复跑短工作负载并保留指标。跨执行器的测量用于诊断。无板并发和控制延迟回归复用：

```sh
python3 scripts/verify.py run --name gate-g-mock -- \
  cargo test --locked -p server --test p0_08_gate_g --test ext_b_live_sources
```

Gate G Mock 场景验证四个消费者中慢端的独立跳过、正常采集与录制完整性，以及探针 Actor 的 P0 延迟。真实 DAP 端到端延迟需在目标工作流单独采集。

## 受控实板 / Configured hardware

自托管 HIL 工作流在专用板上做采集、封存和离线回读。提供与板上固件一致的 ELF、明确的探针选择器和至少一个可安全读取的表达式。示例中的路径和选择器按实验台填写。

```sh
python3 scripts/verify.py run --name hil-poll --timeout 120 -- \
  python3 scripts/haltd-workload.py hil --probe probe-rs --device STM32F103C8 \
    --selector 'VID:PID:SERIAL' --elf firmware.elf --expr g_counter --rate 100
```

J-Link 的 HSS 场景可传 `--sampling hss`，按预算设置速率并重复 `--expr`。HIL 烟测通过 CLI 采集，无烧写或单步步骤。它报告实际采样模式、实测速率、CLI 丢失计数和回读样本数。该计数的观察范围以当前后端与命令输出为准。XR-DAP 的采集走守护进程，可用自己的工作流在同一归档入口下运行。

HIL 仓库变量为 `HIL_PROBE`、`HIL_TARGET`、`HIL_SELECTOR`、`HIL_ELF`、`HIL_EXPRESSIONS`，以及可选的 `HIL_MODE`、`HIL_RATE`、`HIL_SPEED_KHZ`。表达式列表按 shell 引号拆分。设置 `HIL_ENABLED=true` 才运行定时任务。日志与录波保存在自托管工作区的 `.cache/verification/`。

J-Link 可用 `jlbench --actor-baseline` 采集直接调用与 Actor P0 延迟，方法见 [J-Link 笔记](jlink-notes.md)。发布级长稳使用同板同固件，按真实使用量测 Live Watch、采样、录制和多客户端，记录 P0 及 DAP P99、进程资源、各层丢失和回放完整性。历史证据见[验证记录](verification.md)。

## 归档和基线 / Archives and baselines

通用入口用 `scripts/verify.py run --name NAME -- COMMAND …`。每次新建一个唯一目录并通过 `HALTD_VERIFY_DIR` 告知命令保存路径。目录含 `run.json`、原始 stdout/stderr 和工作负载文件，失败、中断和超时也会留记录。命令的资源统计只用于粗看整个命令成本。Haltd 进程的阶段指标读 `metrics.json`。

在同一稳定主机重复测量，以实测波动决定允许增量，保留参考构建、场景条件和验收结果，避免用一次短跑的数字给出通用阈值。对比示例中的上限仅演示参数。CPU 单位是百分点，RSS 单位是 MiB。

```sh
python3 scripts/verify.py compare BASELINE_DIR CANDIDATE_DIR \
  --budget idle.cpuAveragePct=0.5 \
  --budget capture.cpuAveragePct=2 \
  --budget capture.sampledPeakRssMiB=8
```

比较要求两次运行成功且主机和场景配置一致。回归判断同时核对吞吐、丢失和输入节拍。延迟或资源变化的发布结论附证据 ID，明确构建、测量范围与测试条件。原始录波与本地测量结果保存在项目缓存，默认不随源码发布。
