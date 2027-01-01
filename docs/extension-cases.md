# 内置功能扩展化案例 / Extension case studies

Haltd 的扩展机制经过了实际功能的反复迁移。FFT、反汇编和 Live Watch 分别展示高频计算、可选解码与持续读板如何复用同一个宿主。下面的提交、实现和回归可以用来复查每次设计调整。

## FFT：从独立面板到原生扩展

**试用。** 在 [Timeline](webui.md) 框选一段波形，再点 FFT。可以用实测信号，也可以用[无板工作负载](performance.md)生成 50 Hz 的 HLREC v3 Run，在工作台回放后框选分析。要让录波出现在工程历史列表，可将生成的 Run 整个目录复制到目标工作区的 `.haltd/runs/`。

**迁移反例。** [d2edcc8](https://github.com/Waterkey3rd/Haltd/commit/d2edcc8) 移除了硬编码面板，将内置 FFT 放进 iframe。这个路径随后需要处理 VS Code 多层嵌套的 CSP 祖先限制和插件面板失效。离线轨迹也暴露出时间基准问题：先把绝对纳秒时间戳转成 `f64` 会丢失低位，重采样改成先在整数域减去起点。[add4cfd](https://github.com/Waterkey3rd/Haltd/commit/add4cfd) · [3348524](https://github.com/Waterkey3rd/Haltd/commit/3348524) · [8158a62](https://github.com/Waterkey3rd/Haltd/commit/8158a62)

**现在的边界。** 内置 [FFT 面板](../webui/src/timeline/FftDockPane.tsx)作为原生 Preact 停靠页，复用工作台的视口、光标与绘图。关闭面板时停止请求，实时模式限频。插件管理器仍能启停内置 FFT，第三方可使用[受限 iframe 扩展](plugins.md#72-受限自定义-uisandbox-iframe-与-bridge-v2)。后端的实时和回放频谱共享 `analysis.spectrum`。[7e962fa](https://github.com/Waterkey3rd/Haltd/commit/7e962fa)

**验证。** [频谱一致性回归](../crates/server/src/rpc/tests.rs)验证同一信号经实时与离线接口返回相同频谱。[分析实现](../crates/analysis/src/spectrum.rs)复用 FFT 计划和缓冲。计算性能的历史变化由 [f707f80](https://github.com/Waterkey3rd/Haltd/commit/f707f80)、[1aa8744](https://github.com/Waterkey3rd/Haltd/commit/1aa8744) 和 [8c4a0ce](https://github.com/Waterkey3rd/Haltd/commit/8c4a0ce) 定位。用无板工作负载做带与不带 `--spectrum` 的同条件测量时，结果范围是守护进程。

## 反汇编：可选解码器、按需快照

**试用。** 装有 Python 3 和 GNU Arm objdump 时，可用 `haltd plugin test optional-plugins/thumb --json` 无板自测。对已知指令地址用 [CLI 离线反汇编](disassembly.md#无探针查看-elf)，或在配对工作台启用解码器查看停机时的目标窗口。运行中快照由用户指定 Flash 地址并手动请求。

**迁移反例。** 初版解码格式是一次进程、一次 JSON 输入输出。读取到格式正确的 JSON 后，进程仍可能以非零状态退出。宿主补上退出状态、超时、管道错误和提供者锁定处理。[4fb3ee3](https://github.com/Waterkey3rd/Haltd/commit/4fb3ee3) · [11612cf](https://github.com/Waterkey3rd/Haltd/commit/11612cf) · [69ca5a8](https://github.com/Waterkey3rd/Haltd/commit/69ca5a8)

**现在的边界。** 引擎执行指令单步，宿主负责读取、分页、限量和生命周期校验，解码器接收 [`disassembly.v1`](../crates/operator/src/decoder.rs) 字节快照。工作台按需加载面板，运行中 Flash 快照走一次低优先级读取并标记为非原子。[1d8b4dc](https://github.com/Waterkey3rd/Haltd/commit/1d8b4dc) · [8cbe20c](https://github.com/Waterkey3rd/Haltd/commit/8cbe20c)

**验证。** [`decoder_pin_timeout_and_exit_status_are_enforced`](../crates/server/tests/web_operator.rs)覆盖文件摘要、超时和带合法 JSON 的非零退出。运行中快照的[实板记录](disassembly.md#运行中-flash-快照)标明 J-Link、MCU、SWD 和负载范围。

## Live Watch：从逐项刷新到分阶段批读

**试用。** 在工作台加载 ELF，用 Live Watch 展开结构体或指针。连接前可检查静态布局，连接并配对后可观察展开项的实时值。切换面板后，隐藏视图暂停轮询。

**迁移反例。** Live Watch 接入 `UiExtensionRegistry` 和 `symbols.inspect` 后，初期仍逐项发查询。展开同一个动态对象下的多行会重复解析和读板。缓存也曾把一条读取结果的年龄当成整个表达式的有效期，导致首跳命中缓存、下一跳合法读取时被过早拒绝。[83a2b5f](https://github.com/Waterkey3rd/Haltd/commit/83a2b5f) · [37b9086](https://github.com/Waterkey3rd/Haltd/commit/37b9086)

**现在的边界。** 扩展按可见和到期行组批，宿主归并公共路径及允许的 RAM 区间。固定描述可复用，动态指针只在同一批次内共享解析。真实结果经过代次与修订复核才发布。内置扩展使用宿主权限，外置 UI 走自身允许的 RPC。[996e5b6](https://github.com/Waterkey3rd/Haltd/commit/996e5b6) · [实现与入口](plugins.md#74-高性能内置-ui-扩展示例--live-watch)

**验证。** [批量集成测试](../crates/server/tests/p0_07_reload.rs)对 30 个指针下的元素、40 个静态标量和一个无效表达式做两阶段 P3 调用。第二次请求换指针，结果随之更新。P3 次数是宿主侧指标，USB 传输由具体探针决定。前端调度见 [WatchClient 测试](../webui/src/watchClient.test.ts)。

## 复跑 / Reproduce

```sh
cargo test --locked -p server offline_fft_is_read_only_and_matches_live_spectrum
cargo test --locked -p server --test web_operator decoder_pin_timeout_and_exit_status_are_enforced
cargo test --locked -p server --test p0_07_reload live_batch_follows_pointer_once_then_reads_all_thirty_fields_together
npm --prefix webui test -- src/watchClient.test.ts
```

Live Watch 的集成夹具需要 ARM GCC。SVD 也有[独立注册与卸载](../webui/src/timeline/extensions/svd.tsx)的内置扩展示例。编写独立插件可从 [UART 数据源](../plugins/uart-serial) 和 [printf 解析器](../plugins/printf-parser) 开始。
