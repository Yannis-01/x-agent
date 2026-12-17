# Proposal

## Why

Core 目前没有对自身进程内存、缺页次数和活跃会话数的持续采集：可观测性只有操作记录、工具/存储遥测与当前值登记组件，排障时缺少进程内存水位的时间线。《轻量内存监控（lightweight_memory_monitor）详细设计》要求以独立插件定时采集这些数值，在插件激活和退役时各采集一次边界点，把样本保存为可查询的内存样本，并经 ITF-I16 导出 7 项指标。配套变更 `observability-current-values-p1` 已在两仓交付 ITF-I16 当前值登记服务、契约注册表的指标子集与 bootstrap 装配，本变更据此交付设计的全部三个阶段（P0、P1、P2）。

## What Changes

- 在 CodeAgentContracts 新增契约 crate `lightweight-memory-monitor-contracts`：只读查询服务槽 `MemorySamplingService`（服务名 `codeagent.observability.lightweightmemory`）以及周期样本、边界点样本、进程内存、宿主机内存等样本类型。
- 在 CodeAgentContracts 的契约注册表登记 7 项 Observable Gauge 指标与 4 个维度属性，注册表版本由 1.0 升为 1.1，重新生成 Rust 标识；同步更新注册表的“初版”断言。
- 新增 Core 插件 `lightweight_memory_monitor`（`crates/core/plugins/observability/lightweight-memory-monitor/`）：Linux、Windows、macOS 三份平台读取器，`MemoryCollector`，无锁读取的 `MemorySampleStore`，定时采样任务，激活/退役边界点采集，并发布 `MemorySamplingService`。
- 插件经 ITF-I16（`CurrentValueRegistrationService`）登记 7 项 Observable Gauge 回调：3 项周期指标读取最新样本，4 项边界点指标在激活与退役时各导出一次，退役时在有过导出读取的前提下等待一次读取；`role` 属性按进程启动方式取 `headless` 或 `server`。
- bootstrap 以设计默认配置（采样关闭、采样间隔 30 秒、宿主机内存关闭）挂载该插件；插件登记到 Core 插件清单并重新生成 catalog，同时补充插件边界文档。
- 三个配置项可由环境变量覆盖：`CODEAGENT_LIGHTWEIGHT_MEMORY_MONITOR_SAMPLING_ENABLED`、`CODEAGENT_LIGHTWEIGHT_MEMORY_MONITOR_SAMPLING_INTERVAL_SECONDS`、`CODEAGENT_LIGHTWEIGHT_MEMORY_MONITOR_HOST_MEMORY_ENABLED`，变量经 environment-management 插件声明与读取；取值非法时插件不启动。这是契约注册表配置项登记落地前的过渡安排。
- 按配套变更留下的交接项，在 `observability-service` 的公开接口测试中补充首个真实 Observable 条目的“登记成功—导出—撤销”用例。

## Capabilities

### New Capabilities

- `memory-sampling`: 周期采集 Core 自身进程内存、缺页次数、宿主机内存与活跃会话数并汇总为样本；单项读取失败或缺席时只缺席该项并标记样本不完整；插件激活和退役时各采集一次边界点；采集有耗时上限；定时任务 panic 的重建与停用规则。
- `memory-sample-query`: 经 `MemorySamplingService` 只读查询最新样本、一段时间内的样本和边界点样本；样本不存在时返回空；退役后停止接纳查询；最近样本有界保留。
- `memory-monitor-assembly`: 插件的默认配置值、配置项的环境变量覆盖与非法取值处理、采样间隔的合法范围、以及插件在 Core 插件清单中的登记。
- `memory-metrics-export`: 采样启用时经 ITF-I16 登记指标回调并导出；周期指标读取最新样本，边界点指标每个边界点只导出一次；属性取值由启动方式决定；登记被拒绝时插件不启动；登记随退役撤销。

### Modified Capabilities

- `observability-metric-registry`: 契约注册表新增 7 项 Observable Gauge 指标与 4 个维度属性，版本升为 1.1；原“初版只有两项计数、没有属性”的断言随之更新。

## Impact

- **跨仓依赖**：契约 crate、注册表文件与生成物位于 CodeAgentContracts（同级检出 `D:\Projects\CodeAgentContracts`）。开发期间 Core 沿用工作区现有的临时 `[patch]`，指向该检出的 `target/local-package/crates/<crate>`；提交前移除。最终状态依赖契约仓默认分支合入后 `cargo update` 刷新 `Cargo.lock`。
- **代码**：新增插件 crate；`crates/core/bootstrap` 增加依赖并在运行时插件装配链中挂载；根 `Cargo.toml` 新增 workspace 成员与依赖；`contracts/core-plugins.json` 新增条目并重新生成 `core-plugin-catalog`；`docs/plugin-boundaries.md` 新增一行；契约仓的 `contracts/registry/*.json`、生成物与注册表测试有改动；`observability-service/tests/current_values.rs` 新增一个用例。
- **依赖**：`libc`（Linux、macOS）与 `windows-sys` 0.61（Windows，特性 `Win32_System_ProcessStatus`、`Win32_System_Threading`、`Win32_System_SystemInformation`）由插件 crate 自行声明；新增对 `environment-management-contracts` 的依赖；测试新增 `opentelemetry_sdk` 0.31 开发依赖（与 `observability-service` 的声明一致）。插件生产代码不依赖 OTel SDK，导出只经 ITF-I16。
- **行为**：默认配置下不采样、不登记指标，`MemorySamplingService` 已发布但查询返回空。设置环境变量启用采样后：OTLP 开启时新增 7 项指标；OTLP 关闭时登记照常接纳但不导出，退役不等待。不改变 `/perf` 接口、HTTP 接口、事件与持久化格式；不写文件。
- **运行时配置**：默认值固定为采样关闭、间隔 30 秒、宿主机内存关闭；可通过上述三个环境变量覆盖，激活时读取一次，运行期间改动不生效。
- **与设计的偏差**：宿主机内存采集的默认值由开启改为关闭（用户决策）；配置项在注册表配置通道落地前经环境变量提供（设计原文为不接收环境变量）；`role` 属性只登记 `server` 与 `headless` 两个取值（Core 的启动方式只能区分这两类），设计中的 `other` 交由注册表对未知取值的归并机制兜底；导出作用域名沿用宿主传入的 Meter（`codeagent`），设计期望登记在注册表。
- **关联变更**：`observability-current-values-p1`（已完成）提供本变更消费的 ITF-I16 与注册表；本变更修改它的注册表文件与测试，并完成其 Open Questions 中留给首个 Observable 条目的公开用例。`agent-kernel-separation-p1` 等其他进行中的变更与本变更没有文件重叠。
- **平台验证**：本机为 Windows，Windows 读取器可运行组件测试；Linux 与 macOS 读取器只做编译检查和 procfs 文本解析的单元测试，组件测试需在对应系统上执行。
