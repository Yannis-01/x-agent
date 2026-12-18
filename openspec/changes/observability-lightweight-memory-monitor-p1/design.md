# Design

## Context

动机见 proposal.md 的 Why。当前状态与约束（路径别名：`MM`、`MS`、`MR` = `C:\Users\Yangchenyu\Desktop\out\memory\lightweight_memory_monitor\1215\` 下的 `lightweight_memory_monitor.md`、`lightweight_memory_monitor\memory_sampling.md`、`lightweight_memory_monitor\metric_registration.md`；`CV` = `openspec/changes/observability-current-values-p1/design.md`；`CC` = `D:\Projects\CodeAgentContracts\crates\observability-service-contracts`；`OS` = `crates/core/plugins/observability/observability-service`）：

- **ITF-I16 已就位**（配套变更 `observability-current-values-p1`，两仓均已合入默认分支）。服务槽 `CurrentValueRegistrationService`（服务名 `codeagent.observability.currentvalues`）提供 `register_gauge(caller, MetricId, &[AttributeId], callback) -> Result<Registration, RegistrationError>`（`CC\src\services\current_values.rs:10-46`）。回调形如 `Fn(&mut dyn ValueObserver) -> Result<(), CallbackError>`，用 `observe(CurrentValue, &[AttributeValue])` 提交数据点（`CC\src\current_values.rs:47-62`）。登记是调用方 Fiber 的 effect，卸载时撤销（`CV:164-182`）；每个导出周期同步调用一次回调，回调出错或 panic 时本周期不出该点并计数（`CV:196-206`）；数值类型或维度数量不符时 `observe` 返回错误，维度取值不在登记范围内时归入保留值 `other` 并计违规（`CV:218-225`）。上限为每插件 4096 项、单次回调 1024 个数据点。
- **导出周期的前提**：只有宿主提供导出 Meter（OTLP 开启）时才创建仪表并调用回调；没有 Meter 时登记照常接纳但回调永不执行（`OS\src\plugin\current_values.rs:17-53`）。bootstrap 在运行时装配链开头以 `export_meter()` 挂载该组件（`crates/core/bootstrap/src/service/startup.rs:446-448`），导出周期沿用 bootstrap 现有 OTel 周期导出的 30 秒。
- **注册表**：`D:\Projects\CodeAgentContracts\contracts\registry\metrics.json` 目前只有两项自观测计数，`attributes.json` 为空，版本 `1.0`。标识 `MetricId`、`AttributeId` 由测试内生成器生成到 `CC\src\registry\generated.rs`，改注册表后用 `OBSERVABILITY_REGISTRY_WRITE=1 cargo test -p observability-service-contracts --test registry` 重新生成并逐字节核对；生成器拒绝把 `other` 登记为取值、拒绝引用未登记的维度（`CV:135-143`）。
- **调用写法**：插件用自身上下文经 `ServiceRef::call` 登记——`context.get::<CurrentValueRegistrationService>()` 取得引用后 `.call(|service, caller| service.register_gauge(caller, …))`（`OS\tests\current_values.rs:47-52`）。必需依赖用 `InjectSpec::require::<S>()` 声明（`D:\Projects\CodeAgent-Cordis\crates\cordis-rs\src\service.rs:194-204`）。
- **启动方式**：`LaunchMode` 只有 `Interactive`（默认）与 `NonInteractiveCli`（仅 `--print`/`-p`）；`serve`、SDK、TUI 后端与托管服务走同一条监听 HTTP 的常驻装配路径（`crates/core/contracts/core-runtime-services/src/lifecycle.rs:28-49`、`crates/core/bootstrap/src/cli.rs:905-908`、`944-975`）。插件经可选依赖 `LaunchContextService` 与 `launch_mode(&PluginRunContext)` 读取（`lifecycle.rs:86-91`）。
- **活跃会话数来源**：`OperationQueryService` 在生产装配中未挂载，活跃会话数在现状下为缺席；Core 的 `OperationKind` 没有“会话操作”种类。
- **本地联调**：Core 工作区现有的临时 `[patch]` 把全部契约 crate 指向 `D:\Projects\CodeAgentContracts\target\local-package\crates\<crate>`；该目录是未跟踪的构建产物，两仓都没有生成它的脚本。
- **环境变量**：Core 业务插件的用户配置经 environment-management 插件声明和读取——在插件自己的 `src/env_access.rs` 用 `declare!(crate::PLUGIN_ID, Field::new(NAME)…)` 声明精确变量名，Cordis 就绪后经插件自己的 `ENVIRONMENT` 读取（`crates/core/plugins/infrastructure/environment-management/README.md:21-43`）；11 个业务插件已采用，bootstrap 在运行时插件链开头挂载环境服务（`crates/core/bootstrap/src/service/runtime_plugins.rs:212`）。
- 插件接入方式、`libc`/`windows-sys` 的声明情况、测试布局与编码契约同前一版设计，不变。PB-A 不可用（`Project Brain unavailable`）。

### 横切约定

策略: 翻译→重构
参考源: `MM`、`MS`、`MR`（上列三份设计文档）；ITF-I16 的用法以 `CV` 与 `CC` 的实际源码为准。下文依据以别名加行区间书写。

- 交付设计的全部阶段：P0（契约 crate 与注册表登记）、P1（读取器、采集器、样本存储、定时任务、服务发布）、P2（经 ITF-I16 登记与导出 7 项指标）。插件不依赖 OTel SDK、不自行导出，导出只经 ITF-I16。
- 配置取设计默认值：`sampling.enabled=false`、`sampling.interval=30s`、`host_memory.enabled=false`（宿主机内存默认关闭是用户决策，设计原文为开启）；采样间隔合法范围 1 秒到 60 秒（含两端）。过渡期三项可由环境变量覆盖，变量经 environment-management 插件声明与读取：`CODEAGENT_LIGHTWEIGHT_MEMORY_MONITOR_SAMPLING_ENABLED`、`CODEAGENT_LIGHTWEIGHT_MEMORY_MONITOR_SAMPLING_INTERVAL_SECONDS`、`CODEAGENT_LIGHTWEIGHT_MEMORY_MONITOR_HOST_MEMORY_ENABLED`。开关只接受 `true`、`false`、`1`、`0`；间隔必须是 1 到 60 的整数秒；取值非法时插件准备失败，不回退默认值。不使用 Settings 或特性开关；注册表配置通道落地后再迁移。
- 常量（MS:340-344；MR:453-459）：最近样本保留上限 120 条；样本内存占用上限 128KiB；单次采集耗时上限 1 毫秒；数值合理范围上限 2^60 字节；周期指标 3 项、边界点指标 4 项，每个边界点只导出一次；退役时等待导出读取的上限为一个采样间隔。
- 只读取 Core 自身进程和宿主机的内存计数：不遍历进程表、不打开其他进程、不写文件、不申请提权；导出数据只含数值、时间与枚举类属性，不含路径、命令行、用户名或主机名。
- 读取在 blocking pool 执行；读取失败不写日志，只让该项缺席并标记 `incomplete`。
- 指标名与属性名只引用注册表生成物 `MetricId`、`AttributeId`，不在代码里写名字字符串；属性取值只用登记过的值：`runtime=rust`；`role` 取 `server`（交互式启动）或 `headless`（非交互 CLI），不登记 `other`；`trigger` 取 `startup` 或 `shutdown`；`memory_type` 取 `rss`、`peak_rss`、`virtual`。缺页次数汇总为一个值上报，不区分缺页类型。
- 回调在每个导出周期同步执行，只读内存里现成的样本，不加锁、不做 I/O；回调出错时本周期不出该点，由 `observability_service` 计数，本插件不写日志。
- 采样未启用时不初始化读取器、不采集边界点、不登记指标回调。
- 日志只允许一条：定时任务因重复 panic 被停用时写一条 ERROR，正文为固定句子 `memory_sampling_disabled_after_repeated_panic`，target 为 `codeagent_observability`，不带属性。登记被拒绝时插件启动失败，由插件框架报告，本插件不另写日志。
- 每个挂载代次使用新的样本存储与新的登记，不继承旧代次；旧代次停止接纳后，保留的存储句柄仍可读取旧代次的只读快照。
- 生产代码遵守编码契约：不使用 `unwrap`/`expect`/`panic!`/`unreachable!`、未检查下标、可能溢出的算术；外部输入派生的容量先校验再分配；`unsafe` 块前必须有 `// SAFETY:` 说明；未完整实现处标 `// STUB(...)`。
- 手写 FFI 绑定（macOS）每条签名对照 SDK 头文件核对，优先使用 `std::ffi::c_*` 类型；FFI 输出在边界一次性校验并收窄为契约类型。
- 测试布局遵守两仓规则：单元测试放 `tests/unit/`，经源模块的 `#[cfg(test)]` 与 `#[path]` 挂接；集成测试入口 `tests/<snake_case>.rs`；测试函数前缀 `ut_`/`sdv_`，注释全英文，pub 项有 `///`，crate 根加 `#![warn(missing_docs)]`。
- 依赖边界：插件只依赖 `cordis-plugin-sdk`；契约 crate 可依赖 `cordis-rs`；`opentelemetry_sdk` 只作测试的开发依赖，用于手动采集。
- 知识路由叶子里“必须使用 ylong_runtime”的规则来自 DeepRust 栈，不适用于本仓；本仓统一使用 tokio。

### 知识路由

tags: [c-ffi, async]
routed_skills: [rust-ffi, rust-async]

## Goals / Non-Goals

**Goals:**

- 按设计实现 P0、P1 与 P2：契约与注册表登记、三平台读取器、采集器、样本存储、定时采样、激活/退役边界点、`MemorySamplingService` 发布、7 项指标经 ITF-I16 登记与导出。
- 插件以设计默认配置接入 Core 装配，默认行为为零采集、零登记开销。
- 单元测试用可注入的读取器替身与记录型观察接口覆盖单项缺席、`incomplete`、耗时上限、panic 策略、数据点组成与边界点只导出一次；Windows 读取器与真实 ITF-I16 组件有可运行的集成测试。
- 完成配套变更留下的交接项：首个真实 Observable 条目的公开接口用例。

**Non-Goals:**

- 不实现 ITF-I11、EL-O05 投递核心或注册表的配置项部分；不迁移 bootstrap 现有指标。
- 不接入 Settings 或特性开关；不实现契约注册表的配置项登记。
- 不采集子进程或进程树内存，不写采样文件，不改 `/perf` 接口。
- 不在本机验证 Linux 与 macOS 读取器的运行时取值。

## Decisions

### 文件结构

| 文件 | 职责 | 依据 | 归属任务 |
|---|---|---|---|
| `D:\Projects\CodeAgentContracts\Cargo.toml` | workspace 成员登记 | `D:\Projects\CodeAgentContracts\Cargo.toml:1-25` | 1 |
| `D:\Projects\CodeAgentContracts\CHANGELOG.md` | 契约仓待发布条目：新 crate 与注册表 1.1 | `D:\Projects\CodeAgentContracts\CHANGELOG.md:3-5` | 1 |
| `D:\Projects\CodeAgentContracts\crates\lightweight-memory-monitor-contracts\Cargo.toml` | 契约 crate 清单：依赖 `cordis-rs`、`thiserror` | `CC\Cargo.toml:1-14` | 1 |
| `...\lightweight-memory-monitor-contracts\src\lib.rs` | crate 根：模块声明与再导出 | `CC\src\lib.rs:1-8` | 1 |
| `...\lightweight-memory-monitor-contracts\src\sampling.rs` | 样本类型 `MemorySample`、`LifecycleSample`、`LifecycleTrigger`、`SelfMemory`、`HostMemory`、`SampleRange`、`ReadError` | `MS:235-283` | 1 |
| `...\lightweight-memory-monitor-contracts\src\services\mod.rs` | 服务模块声明 | `CC\src\services\mod.rs:1-7` | 1 |
| `...\lightweight-memory-monitor-contracts\src\services\memory_sampling.rs` | `MemorySampling` trait 与 `MemorySamplingService` 槽 | `MM:74-89` | 1 |
| `...\lightweight-memory-monitor-contracts\tests\contract.rs` | 契约测试：服务名常量、错误显示不含路径 | `specs/memory-sample-query/spec.md` | 1 |
| `D:\Projects\CodeAgentContracts\contracts\registry\metrics.json` | 登记 7 项 Observable Gauge，版本升为 1.1 | `MR:219-227` | 1 |
| `D:\Projects\CodeAgentContracts\contracts\registry\attributes.json` | 登记 4 个维度属性，版本升为 1.1 | `MR:229-236` | 1 |
| `CC\src\registry\generated.rs` | 由生成器重新生成，不手改 | `CC\src\registry\generated.rs:1-2` | 1 |
| `CC\tests\registry.rs` | 更新初版断言并新增本变更条目的用例 | `specs/observability-metric-registry/spec.md` | 1 |
| `Cargo.toml` | workspace 成员、契约 crate 的 git 依赖；开发期在临时 `[patch]` 中加入新 crate | `Cargo.toml:236-259` | 2 |
| `contracts/core-plugins.json` | 插件清单条目 | `contracts/core-plugins.json:10-16` | 2 |
| `crates/core/contracts/core-plugin-catalog/src/lib.rs` | 由脚本重新生成，不手改 | `scripts/generate_core_plugin_catalog.py:31-45` | 2 |
| `docs/plugin-boundaries.md` | 可观测域新增一行 | `docs/plugin-boundaries.md:129` | 2 |
| `crates/core/plugins/observability/lightweight-memory-monitor/Cargo.toml` | 插件清单、`package.metadata.codeagent`、平台依赖与测试依赖 | `OS\Cargo.toml:15-44` | 2 |
| `crates/core/plugins/observability/lightweight-memory-monitor/src/lib.rs` | crate 根与公共再导出 | `OS\src\lib.rs:1-9` | 2 |
| `crates/core/plugins/observability/lightweight-memory-monitor/tests/catalog.rs` | 插件在清单中的登记 | `contracts/core-plugins.json:10-16` | 2 |
| `crates/core/plugins/observability/lightweight-memory-monitor/src/collector/reader.rs` | 读取器 trait `SelfMemoryReader`、`HostMemoryReader` | `MS:193-212` | 3 |
| `crates/core/plugins/observability/lightweight-memory-monitor/src/platform/mod.rs` | 按 `target_os` 选择读取器实现；`#[cfg(test)]` 读取器计数器 | `MS:103-114` | 3 |
| `crates/core/plugins/observability/lightweight-memory-monitor/src/platform/procfs.rs` | procfs 文本解析（纯函数，全平台可测） | `MS:107-116` | 3 |
| `crates/core/plugins/observability/lightweight-memory-monitor/src/platform/linux.rs` | Linux 读取器 | `MS:107-116` | 3 |
| `crates/core/plugins/observability/lightweight-memory-monitor/src/platform/windows.rs` | Windows 读取器：`K32GetProcessMemoryInfo`、`GetProcessTimes`、`GlobalMemoryStatusEx` | `MS:58`、`MS:107-116` | 3 |
| `crates/core/plugins/observability/lightweight-memory-monitor/src/platform/macos.rs` | macOS 读取器：`proc_pidinfo`、`sysctl`、`host_statistics64` | `MS:107-118` | 3 |
| `crates/core/plugins/observability/lightweight-memory-monitor/tests/unit/platform/tests.rs` | procfs 文本解析单元测试 | `MS:107-116` | 3 |
| `crates/core/plugins/observability/lightweight-memory-monitor/tests/platform.rs` | 各平台读取器组件测试（按 `target_os` 门控） | `MS:107-118` | 3 |
| `crates/core/plugins/observability/lightweight-memory-monitor/src/collector.rs` | `MemoryCollector::collect`、`collect_lifecycle`、`plausible_bytes` | `MS:74-101`、`MS:126-135` | 4 |
| `crates/core/plugins/observability/lightweight-memory-monitor/src/store/cell.rs` | 序列锁单元 `SampleCell`、`LifecycleCell`（含待导出标记） | `MS:122-124`、`MR:121-127` | 4 |
| `crates/core/plugins/observability/lightweight-memory-monitor/src/store.rs` | `MemorySampleStore`（读接口、`writer`、`sampling_status`、导出等待通知）与 `SampleWriter` | `MS:122-124`、`MR:121-127` | 4 |
| `crates/core/plugins/observability/lightweight-memory-monitor/tests/unit/collector/tests.rs` | 单项缺席、`incomplete`、数值上限、耗时上限单元测试 | `MS:126-135` | 4 |
| `crates/core/plugins/observability/lightweight-memory-monitor/tests/unit/store/tests.rs` | 序列锁单元、时间段查询、有界环单元测试 | `MS:122-124` | 4 |
| `crates/core/plugins/observability/lightweight-memory-monitor/tests/sampling_service.rs` | 通过公开存储 API 验证查询与保留规则 | `specs/memory-sample-query/spec.md` | 4 |
| `crates/core/plugins/observability/lightweight-memory-monitor/src/plugin/metrics.rs` | `MetricsRegistrar`：维度表、7 项登记、周期与边界点回调、`role` 映射 | `MR:109-127`、`MR:142-172` | 5 |
| `crates/core/plugins/observability/lightweight-memory-monitor/tests/unit/plugin/metrics/tests.rs` | 数据点组成、缺页取值规则、`role` 映射、边界点只导出一次的单元测试 | `MR:247-274` | 5 |
| `crates/core/plugins/observability/lightweight-memory-monitor/tests/support/meter.rs` | 测试辅助：手动采集的指标 Provider 与数据点读取 | `OS\tests\support\meter.rs:46-79` | 5 |
| `crates/core/plugins/observability/lightweight-memory-monitor/tests/export.rs` | 经真实 ITF-I16 组件验证登记、导出、撤销与退役等待 | `specs/memory-metrics-export/spec.md` | 5 |
| `crates/core/plugins/observability/lightweight-memory-monitor/src/plugin/config.rs` | `MemoryMonitorConfig` 默认值、环境变量读取与取值校验 | `MM:135-145`、`environment-management/README.md:21-43` | 6 |
| `crates/core/plugins/observability/lightweight-memory-monitor/src/env_access.rs` | 三个环境变量的声明与读取入口 | `crates/core/plugins/context-management/session-management/src/env_access.rs:1-17` | 6 |
| `crates/core/plugins/observability/lightweight-memory-monitor/src/plugin/counter.rs` | `ActiveSessionCounter` | `MS:124` | 6 |
| `crates/core/plugins/observability/lightweight-memory-monitor/src/plugin/task.rs` | 采样循环 `run_sampling_loop`、边界点采集 `collect_boundary`、退役等待 `wait_for_export` | `MS:97-101`、`MS:132`、`MR:121-127` | 6 |
| `crates/core/plugins/observability/lightweight-memory-monitor/src/plugin/service.rs` | `MemorySampling` 实现：按代次接纳查询的只读视图 | `MM:74-89` | 6 |
| `crates/core/plugins/observability/lightweight-memory-monitor/src/descriptor.rs` | `DESCRIPTOR`、`PLUGIN_ID` | `OS\src\descriptor.rs:1-5` | 6 |
| `crates/core/plugins/observability/lightweight-memory-monitor/src/plugin/factory.rs` | `Factory`、`Activation` | `OS\src\plugin\factory.rs:5-46` | 6 |
| `crates/core/plugins/observability/lightweight-memory-monitor/src/plugin.rs` | Cordis 适配入口：激活与退役顺序、依赖声明 | `MM:114-122` | 6 |
| `crates/core/plugins/observability/lightweight-memory-monitor/tests/unit/plugin/config/tests.rs` | 默认值与间隔范围单元测试 | `MM:135-145` | 6 |
| `crates/core/plugins/observability/lightweight-memory-monitor/tests/unit/plugin/counter/tests.rs` | 活跃会话计数单元测试 | `MS:124` | 6 |
| `crates/core/plugins/observability/lightweight-memory-monitor/tests/unit/plugin/task/tests.rs` | 采样循环 panic 策略、边界点采集与退役等待单元测试 | `MS:132`、`MR:121-127` | 6 |
| `crates/core/plugins/observability/lightweight-memory-monitor/tests/unit/plugin/tests.rs` | 采样关闭时读取器计数为零、不登记指标的单元测试 | `MS:321`、`MM:141` | 6 |
| `crates/core/bootstrap/Cargo.toml` | 增加对插件 crate 的依赖 | `crates/core/bootstrap/Cargo.toml:99` | 6 |
| `crates/core/bootstrap/src/service/runtime_plugins.rs` | 在运行时装配链以默认配置挂载插件 | `crates/core/bootstrap/src/service/runtime_plugins.rs:437-446` | 6 |
| `crates/core/plugins/observability/lightweight-memory-monitor/tests/contract.rs` | 工厂拒绝其他逻辑插件的组件 | `OS\tests\contract.rs:1-32` | 7 |
| `crates/core/plugins/observability/lightweight-memory-monitor/tests/plugin.rs` | 插件生命周期套件入口 | `OS\tests\plugin.rs:1-37` | 7 |
| `crates/core/plugins/observability/lightweight-memory-monitor/tests/plugin/memory_sampling.rs` | 启用/关闭采样、边界点、退役、代次隔离、登记被拒绝的集成测试 | `specs/memory-sampling/spec.md` | 7 |
| `crates/core/plugins/observability/lightweight-memory-monitor/tests/support/mod.rs` | 集成测试替身与运行时辅助（含拒绝登记的 `CurrentValues` 替身） | `OS\tests\plugin.rs:19-36` | 7 |
| `crates/core/plugins/observability/lightweight-memory-monitor/tests/config_environment.rs` | 经真实环境插件验证环境变量覆盖与非法取值 | `environment-management/README.md:87` | 7 |
| `OS\tests\current_values.rs` | 交接项：首个真实 Observable 条目的“登记成功—导出—撤销”公开用例 | `CV:276-278` | 7 |

### D1-1. 模块划分与依赖方向

插件 crate `codeagent-plugin-lightweight-memory-monitor` 放在 `crates/core/plugins/observability/lightweight-memory-monitor/`，`src/plugin.rs` 是 Cordis 适配入口；读取器、采集器、存储与指标回调是不依赖 Cordis 的业务模块。数据只从读取器流向采集器、再流向样本存储；样本存储被只读服务视图与 ITF-I16 回调读取。指标回调只提交数值与枚举属性，不接触 OTel 类型。

依赖：`cordis-plugin-sdk`、`core-contracts`、`core-plugin-catalog`、`core-runtime-services`（`LaunchContextService` 与 `launch_mode`）、`environment-management-contracts`（环境变量声明与读取）、`lightweight-memory-monitor-contracts`、`observability-service-contracts`（ITF-I16 契约与注册表标识）、`tokio`、`tracing`、`thiserror`；按目标平台声明 `libc` 或 `windows-sys` 0.61。测试开发依赖新增 `opentelemetry` 与 `opentelemetry_sdk` 0.31（`default-features = false`，特性 `metrics`、`experimental_metrics_custom_reader`，与 `OS\Cargo.toml:36-44` 一致）、`codeagent-plugin-observability-service`（路径依赖，用于挂载真实的 `CurrentValuesPlugin`）与 `codeagent-plugin-environment-management`（路径依赖，启用 `test-support`）。

备选“让插件直接依赖 OTel SDK 自建 meter”被设计否决（MR:60-66）；备选“把回调与装配合并进 `plugin.rs`”被否决：回调的测试需要记录型观察接口，独立模块更易注入。

### D1-2. 契约 crate 与服务槽

契约 crate `lightweight-memory-monitor-contracts` 放在 CodeAgentContracts 的 `crates/` 下并登记为 workspace 成员，清单格式照 `observability-service-contracts`（`edition 2024`、`license MIT`，依赖 `cordis-rs.workspace` 与 `thiserror 2`）。

`src/sampling.rs` 定义样本类型（字段照 MM 与 MS 的数据模型），`src/services/memory_sampling.rs` 定义：

```rust
pub trait MemorySampling: Send + Sync + 'static {
    fn latest(&self) -> Option<MemorySample>;
    fn recent(&self, range: SampleRange) -> Vec<MemorySample>;
    fn lifecycle(&self, trigger: LifecycleTrigger) -> Option<LifecycleSample>;
}
pub struct MemorySamplingService(Arc<dyn MemorySampling>);
impl cordis_rs::Service for MemorySamplingService {
    const NAME: &'static str = "codeagent.observability.lightweightmemory";
}
```

`MemorySamplingService::new(backend)` 与三个转发方法按 `OperationQueryService` 的写法（`CC\src\services\operations.rs:35-55`）。

### D1-3. 配置：设计默认值与环境变量覆盖

`MemoryMonitorConfig { sampling_enabled: bool, sampling_interval: Duration, host_memory_enabled: bool }`，`Default` 取设计默认值（采样关闭、30 秒、宿主机内存关闭）。`validate` 检查 `sampling_interval` 在 `1s..=60s`（含两端），否则返回 `ConfigError::IntervalOutOfRange`；`Plugin::prepare` 调用 `validate`，失败即准备失败。

`MemoryMonitorConfig::from_environment()` 在激活时经插件自己的 `env_access` 读取三个变量（D1-1 的 `environment-management-contracts`），变量声明放在 `src/env_access.rs`：

| 变量 | 未设置时 | 非法取值 |
|---|---|---|
| `CODEAGENT_LIGHTWEIGHT_MEMORY_MONITOR_SAMPLING_ENABLED` | `false` | 不是 `true`/`false`/`1`/`0` → `ConfigError::InvalidSwitch` |
| `CODEAGENT_LIGHTWEIGHT_MEMORY_MONITOR_SAMPLING_INTERVAL_SECONDS` | `30s` | 不是整数或不在 1..=60 → `ConfigError::IntervalOutOfRange` |
| `CODEAGENT_LIGHTWEIGHT_MEMORY_MONITOR_HOST_MEMORY_ENABLED` | `false` | 同第一行 |

间隔按原始字符串读取并由插件自己解析，不使用环境插件的整数规则：那样非法值会回退到默认值，与设计“取值超出范围时插件启动失败”的规定不符。bootstrap 传 `MemoryMonitorConfig::default()`，插件在 `apply` 中以环境变量的取值覆盖默认值。注册表配置通道（ITF-X09）落地后，这三项迁移到注册表登记并移除环境变量声明。

备选“默认开启采样”被否决：会在评审完成前让所有产品自动导出指标。备选“Settings 配置键”被否决：需要登记字段与 schema，接入更重，且设计是激活时读取一次。

### D1-4. 平台读取器与 FFI 纪律

两个 trait（MS:193-212）：`SelfMemoryReader::read() -> Result<SelfMemory, ReadError>`、`process_start_time() -> Result<SystemTime, ReadError>`；`HostMemoryReader::read() -> Result<HostMemory, ReadError>`。平台实现取值来源照 MS:107-116：

| 平台 | `read` | `process_start_time` |
|---|---|---|
| Linux | `/proc/self/status` 的 `VmRSS`、`VmHWM`、`VmSize`、`VmData`（kB）；`/proc/self/stat` 第 10、12 字段 `minflt`、`majflt`，两者之和填入 `faults_total` | `/proc/self/stat` 第 22 字段 `starttime` 除以 `sysconf(_SC_CLK_TCK)` 加 `/proc/stat` 的 `btime` |
| Windows | `K32GetProcessMemoryInfo` 的 `WorkingSetSize`、`PeakWorkingSetSize`、`PrivateUsage`、`PageFaultCount`（填入 `faults_total`） | `GetProcessTimes` 的创建时间 |
| macOS | `proc_pidinfo(PROC_PIDTASKINFO)` 的 `pti_resident_size`、`pti_virtual_size`；不提供峰值与缺页 | `proc_pidinfo(PROC_PIDTBSDINFO)` 的 `pbi_start_tvsec` |

宿主机内存：Linux 读 `/proc/meminfo` 的 `MemTotal`、`MemAvailable`、`SwapTotal`、`SwapFree`；Windows 用 `GlobalMemoryStatusEx` 的 `ullTotalPhys`、`ullAvailPhys`、`ullTotalPageFile`、`ullAvailPageFile`；macOS 用 `sysctl hw.memsize`、`host_statistics64` 的空闲页与非活跃页之和、`sysctl vm.swapusage`。

FFI 纪律：Windows 只用 `windows-sys` 已生成的绑定；macOS 的 `proc_pidinfo`、`host_statistics64` 及其结构体若 `libc` 未提供则手写 `#[repr(C)]` 定义，每条签名与 SDK 头文件逐一核对，使用 `std::ffi::c_*` 类型，每个 `unsafe` 块前写 `// SAFETY:`。系统调用失败时返回 `ReadError::Unavailable`，不 panic。procfs 文本解析放在纯函数模块 `platform/procfs.rs`，在所有平台上做单元测试。

### D1-5. 采集器：单项缺席、`incomplete` 与耗时上限

`MemoryCollector::collect()` 顺序读取自身进程内存、宿主机内存（仅 `host_memory_enabled` 时）、活跃会话数，`taken_at` 在开始时取 `SystemTime::now()`，`seq` 由采集器递增分配（从 1 起，`saturating_add`）。每个数据项独立处理：

- 读取返回 `Err`，或读到的字节数经 `plausible_bytes` 判定大于 2^60（含边界值 2^60 本身被接受），该项为 `None`。
- 每项开始前检查 `Instant::now() >= deadline`，已超时的项直接为 `None`；`deadline = 开始时刻 + collect_timeout`，默认 1 毫秒，测试可注入更小的值。
- `incomplete = self_memory.is_none() || (host_memory_enabled && host.is_none()) || active_sessions.is_none()`。

`collect_lifecycle(trigger)` 不读宿主机内存，另外计算 `uptime_seconds`：`taken_at.duration_since(process_start)` 成功时为 `Some(秒数)`，进程启动时刻未知或晚于 `taken_at` 时为 `None`。两者都不返回错误。

备选“用 `tokio::time::timeout` 包住整个 blocking 调用”被否决：线程池调度延迟会计入时限，使边界样本经常整体缺席。

### D1-6. 样本存储：安全原子变量序列锁与有界环

`MemorySampleStore` 提供 `latest()`、`recent(range)`、`lifecycle(trigger)`、`sampling_status()`、`writer()`，以及供退役等待使用的 `mark_collected()`、`shutdown_exported()`；`SampleWriter` 不实现 `Clone`，由采样任务唯一持有，提供 `push_periodic`、`push_lifecycle`、`set_status`。

存储布局：一个最新样本单元、120 个历史单元组成的环（按 `seq % 120` 写入）、启动与退出两个边界点单元。每个单元是只用 `std::sync::atomic` 实现的序列锁：写者把 `version` 加一成奇数，写入各字段的原子量与存在位，再把 `version` 加一成偶数并 `Release` 发布；读者读取前后各取一次 `version`（`Acquire`），奇数或两次不等则重试。读取不加锁、不做 I/O，也不需要 `unsafe`；`seq == 0` 表示单元尚无样本。边界点单元另带 `pending: AtomicBool`，由写者置位、回调成功导出后清位（见 D1-14）。总占用约 120 × 160 字节，低于 128KiB。

`recent(range)` 遍历历史单元，保留 `start <= taken_at < end` 的样本并按 `seq` 升序返回；`start >= end` 时返回空列表。`sampling_status` 取 `Inactive`、`Active`、`Disabled`。

备选“用 `Mutex<VecDeque>` 保存历史”被否决：设计要求查询与回调读取不加锁。备选“引入 `arc-swap`”被否决：新增依赖种类。

### D1-7. 活跃会话计数

`ActiveSessionCounter` 持有激活时经 `ctx.service_snapshot::<OperationQueryService>()` 取得的可选服务句柄。`count()` 的规则：

- 服务缺席，或 `health()`、`recent()` 任一返回错误：`None`。
- `health().retained == 0`：`Some(0)`；否则以 `retained` 为上限调用 `recent()`，统计 `state` 为 `Active` 或 `Finishing` 且操作种类属于会话操作的记录数。
- “会话操作”由 `is_session_operation(OperationKind)` 判定；Core 现有 `OperationKind` 没有会话种类，该函数对现有全部变体返回 `false`（穷举匹配），并标注 `// STUB(session operation kind is not defined yet)`。因此生产装配中计数为 `None`，服务可用时为 0。

### D1-8. 定时任务与 panic 策略

激活（采样启用时，顺序照 MM:118）：在 `spawn_blocking` 中读取进程启动时刻并采集启动边界点；登记 7 项指标回调（D1-11）；发布 `MemorySamplingService`；`ctx.spawn_task` 启动采样循环。循环用 `tokio::time::interval(sampling_interval)`（`MissedTickBehavior::Skip`），每个 tick 在 `spawn_blocking` 中调用 `collect()` 并写入存储；循环同时等待代次取消信号，取消即退出。

panic 策略（MS:132）：`spawn_blocking` 返回的 `JoinError::is_panic()` 记一次 panic；第一次之后继续下一 tick，第二次之后把状态置为 `Disabled`、写唯一允许的 ERROR 日志并退出循环。启动边界点采集 panic 时启动边界点缺席，插件照常激活，不计入该策略。

### D1-9. 契约类型相对设计的三处调整

- `LifecycleSample.uptime_seconds` 取 `Option<f64>`：设计的数据模型写 `f64`，但同一设计的异常表要求“进程启动时刻读取失败时不输出运行时长”。
- 新增 `SampleRange { start: SystemTime, end: SystemTime }` 作为 `recent` 的入参。
- `ReadError` 取 `Unavailable` 与 `InvalidValue` 两个变体，`Display` 文本为固定句子。

### D1-10. 注册表登记内容

在 `contracts/registry/attributes.json` 登记 4 个维度属性（`usage` 均为 `dimension`、`type` 均为 `enum`），两个注册表文件的 `version` 由 `1.0` 升为 `1.1`（登记项只增，算次版本变更）：

| 属性 | 取值 | 来源 |
|---|---|---|
| `memory_type` | `rss`、`peak_rss`、`virtual` | MR:233 |
| `runtime` | `rust` | MR:234 |
| `role` | `server`、`headless` | MR:235；取值范围按用户决策缩减为两类 |
| `trigger` | `startup`、`shutdown` | MR:236 |

在 `contracts/registry/metrics.json` 登记 7 项指标，`kind` 均为 `observable_gauge`，`source` 均为 `lightweight_memory_monitor 详细设计 metric_registration.md 5.4`（MR:219-227）：

| 指标 | `number` | `unit` | `dimensions` |
|---|---|---|---|
| `codeagent.process.memory.bytes` | `u64` | `By` | `memory_type`、`runtime`、`role` |
| `codeagent.process.sessions.active` | `u64` | `{session}` | `runtime`、`role` |
| `codeagent.process.memory.page_faults` | `u64` | `{fault}` | `runtime`、`role` |
| `codeagent.process.memory.lifecycle.bytes` | `u64` | `By` | `memory_type`、`runtime`、`role`、`trigger` |
| `codeagent.process.sessions.lifecycle.active` | `u64` | `{session}` | `runtime`、`role`、`trigger` |
| `codeagent.process.memory.lifecycle.page_faults` | `u64` | `{fault}` | `runtime`、`role`、`trigger` |
| `codeagent.process.uptime.seconds` | `f64` | `s` | `runtime`、`role`、`trigger` |

登记后用 `OBSERVABILITY_REGISTRY_WRITE=1 cargo test -p observability-service-contracts --test registry` 重新生成 `CC\src\registry\generated.rs`，再不带该变量运行同一测试确认逐字节一致；生成的标识为 `MetricId::CodeagentProcessMemoryBytes` 等 7 个变体与 `AttributeId::{MemoryType, Runtime, Role, Trigger, SystemPagingFaultType}`。配套变更中三条断言“初版”状态的测试（`sdv_initial_registry_registers_two_self_observation_counters`、`sdv_initial_registry_registers_no_attribute`、`sdv_attribute_id_has_no_variant_in_initial_registry`）与版本断言 `sdv_generated_version_and_other_value` 随之改写为新状态。

### D1-11. 指标登记与回调

`MetricsRegistrar::register(ctx, store, role)` 用插件自身上下文经 `CurrentValueRegistrationService` 登记 7 项 Observable Gauge 回调，每项指标一份（MR:109-111、MR:146）：

| 登记 | `MetricId` | 登记的维度（顺序即提交顺序） | 读取的数据 |
|---|---|---|---|
| R1 | `CodeagentProcessMemoryBytes` | `memory_type`、`runtime`、`role` | 最新样本：`rss`、`peak_rss`、`virtual` 各一个点 |
| R2 | `CodeagentProcessSessionsActive` | `runtime`、`role` | 最新样本的 `active_sessions` |
| R3 | `CodeagentProcessMemoryPageFaults` | `runtime`、`role` | 最新样本的 `faults_total` |
| R4 | `CodeagentProcessMemoryLifecycleBytes` | `memory_type`、`runtime`、`role`、`trigger` | 待导出边界点的内存 |
| R5 | `CodeagentProcessSessionsLifecycleActive` | `runtime`、`role`、`trigger` | 待导出边界点的活跃会话数 |
| R6 | `CodeagentProcessMemoryLifecyclePageFaults` | `runtime`、`role`、`trigger` | 待导出边界点的 `faults_total` |
| R7 | `CodeagentProcessUptimeSeconds` | `runtime`、`role`、`trigger` | 待导出边界点的 `uptime_seconds` |

取值规则（MR:113-119、MR:247-263）：

- `runtime` 恒为 `rust`。`role` 由 `core_runtime_services::launch_mode(&PluginRunContext)` 决定：`NonInteractiveCli` 为 `headless`，`Interactive` 为 `server`。
- 样本或字段为 `None` 时不提交对应数据点；最新样本不存在时周期指标不出任何点。
- 缺页：只上报汇总值。Linux 读取器把次要与重要缺页之和填入 `faults_total`（饱和加法，任一缺失时总数缺席），Windows 读取器把 `PageFaultCount` 填入 `faults_total`；`faults_total` 存在时经 R3（边界点经 R6）提交一个点，macOS 没有该值、不出点。样本里仍保留 `faults_minor`、`faults_major` 供诊断查询，不导出。
- 每个回调只读存储单元，不加锁、不做 I/O；提交时按登记的维度顺序给出 `AttributeValue::Text`。任一 `observe` 返回错误即以 `Err` 结束该回调，由 `observability_service` 丢弃本周期该登记的全部点并计数。

登记句柄由插件代次持有，随 `apply` 的状态移入退役清理；任一登记被拒绝时 `apply` 返回错误、插件不启动（MR:134）。登记调用发生在插件自身的 Fiber 上，`CallerUnavailable`、`CallerClosing` 不会出现。

备选“区分次要与重要缺页、各上报一个带缺页类型的点”被否决（用户决策）：那样缺页的周期指标与边界点指标都要各登记“分类型”与“总数”两份，7 项指标变成 9 项登记，还要额外登记语义约定属性 `system.paging.fault.type`；汇总为一个值后每项指标恰好一份登记。

### D1-12. 边界点只导出一次与退役等待

- 写者在采集启动、退出边界点时把对应单元的 `pending` 置位。边界点回调按 R4–R7 读取 `pending` 的边界点：把该边界点的全部数据点提交成功后，用 `compare_exchange` 清掉 `pending`，之后的周期不再提交；任一提交失败则保留 `pending`，留待下一周期。
- 任一回调被调用时调用 `store.mark_collected()`，记录“本代次已有导出读取发生”。
- 退役顺序（MM:119）：停止采样循环；在 `spawn_blocking` 中采集退出边界点；若本代次已有导出读取，则以 `tokio::time::timeout(sampling_interval, store.shutdown_exported())` 等待退出边界点被导出一次，超时即放弃、不补发；随后丢弃登记句柄（撤销登记）与写者。没有导出读取发生时（OTLP 关闭、没有导出 Meter）不等待，直接进入撤销。

备选“无条件等待一个采样间隔”被否决：OTLP 关闭时回调永不执行，每次退役都会多等最多 30 秒。

### D1-13. 装配、清单与跨仓工作方式

- Core 根 `Cargo.toml`：workspace 成员加插件目录；`[workspace.dependencies]` 加 `lightweight-memory-monitor-contracts` 的 git 依赖（与 `observability-service-contracts` 同源）；开发期在现有临时 `[patch]` 块中加入该 crate，路径为 `../CodeAgentContracts/target/local-package/crates/lightweight-memory-monitor-contracts`。生成 `target/local-package` 的命令两仓都没有跟踪，按 Open Questions 在实现阶段确认。
- `contracts/core-plugins.json` 新增条目：`plugin_id = "lightweight_memory_monitor"`、`domain = "observability"`、`directory = "crates/core/plugins/observability/lightweight-memory-monitor"`、`package = "codeagent-plugin-lightweight-memory-monitor"`、`delivery = "mvp"`；运行 `python -B scripts/generate_core_plugin_catalog.py` 重新生成 catalog。`ssot` 字段不改（见 Open Questions）。
- bootstrap：`Cargo.toml` 增加插件依赖；`runtime_plugins.rs` 在运行时插件链末尾以 `mount_service::<_, MemorySamplingService>(LightweightMemoryMonitorPlugin::default(), MemoryMonitorConfig::default())` 挂载。插件在 `inject` 中声明 `InjectSpec::none().require::<CurrentValueRegistrationService>().optional::<OperationQueryService>().optional::<LaunchContextService>()`；`CurrentValuesPlugin` 已在装配链开头挂载。
- `DESCRIPTOR` 用 `core_plugin_catalog::find("lightweight_memory_monitor")` 取目录项，写法照 `OS\src\descriptor.rs`；其中不可避免的 `expect` 按编码契约加 `// PANIC-SAFETY:` 说明。
- `docs/plugin-boundaries.md` 在可观测域 `observability_service` 行之后新增一行。

### D1-14. 日志与可观测

插件自身不建 span、不设计数指标。读取失败只在 `incomplete` 标记里体现；回调失败由 `observability_service` 计数；登记被拒绝以启动失败报告。唯一的日志是 D1-8 的停用 ERROR。

### D1-15. 配套变更的交接项

配套变更的 Open Questions 要求首个真实 Observable 条目登记时，在 `OS\tests\current_values.rs` 补充经公开接口的“登记成功—导出—撤销”用例（`CV:276-278`）。本变更以 `MetricId::CodeagentProcessSessionsActive` 新增 `sdv_observable_gauge_registers_exports_and_revokes`：在挂载的测试插件内登记回调，用手动采集读到数据点，卸载后再采集读不到。该文件属于 `observability-service` crate，只新增用例，不改已有用例。

### D1-16. 测试注入与平台验证

- 单元测试通过 `#[cfg(test)]` + `#[path]` 挂接；采集器与采样循环接受任意读取器实现；指标回调接受任意 `ValueObserver` 实现，单元测试用记录型观察接口核对提交的点，不需要 Meter。
- `tests/support/meter.rs` 照 `OS\tests\support\meter.rs:46-79` 提供带手动读取器的 Provider，`collect()` 触发一次采集并读出数据点。
- `tests/export.rs` 用 `Factory` 挂载真实的 `CurrentValuesPlugin`（配置为测试 Meter）与本插件，验证登记、导出、只导出一次、撤销与退役等待；`tests/plugin/memory_sampling.rs` 用拒绝登记的 `CurrentValues` 替身验证启动失败。
- “读取器调用次数为零”通过 `platform::self_memory_reader()` 内的 `#[cfg(test)]` 计数器验证。
- `tests/platform.rs` 按 `target_os` 门控各平台读取器组件测试；本机只运行 Windows 分支。

## Risks / Trade-offs

- [Linux 与 macOS 读取器无法在本机运行验证] → procfs 解析做成纯函数并在全平台测试；FFI 签名逐条对照头文件；组件测试随对应系统的 CI 执行。
- [macOS 手写绑定与头文件漂移会导致静默错误] → 只手写 `libc` 缺失的最小集合，使用 `c_*` 类型，每条签名旁注明对应头文件与函数原型。
- [采样默认关闭；不设置环境变量时采样与指标导出在正式装配下不可见] → 这是设计规定的默认值；需要时经三个环境变量开启，测试覆盖默认值、覆盖与非法取值三类路径。
- [环境变量覆盖偏离设计原文“不接收环境变量”] → 这是注册表配置通道落地前的过渡安排，符合架构 ITF-X09 的取值优先级；通道落地后迁移并移除声明。
- [OTLP 开启时退役最多等待一个采样间隔（默认 30 秒）] → 这是设计规定的上限（MR:123）；只在已有导出读取时等待，OTLP 关闭时零等待。
- [`spawn_blocking` 线程池调度延迟可能让边界点采集超过 1 毫秒] → 时限只约束读取工作本身，退役等待另有上限。
- [注册表改动会使配套变更的“初版”断言失效] → 同一变更内改写这些断言并升版本，逐字节门禁保证生成物一致。
- [契约仓与 Core 仓合入顺序] → 开发期用临时 `[patch]`；合入 Core 前必须先合入契约仓并刷新 `Cargo.lock`。

## Migration Plan

默认配置不启用采样，升级后没有行为变化，也不需要数据迁移。回退时移除 bootstrap 的挂载与清单条目；注册表登记项按“只增”规则保留，契约 crate 可保留。

### 待迁移项（不在本变更范围）

- **把三个配置项迁移到契约注册表的配置项登记**（ITF-X09、`registry/config.json`）。触发条件：可观测模块 W1 的配置项部分落地。迁移范围：`src/env_access.rs` 的三个声明、`MemoryMonitorConfig::from_environment` 与对应测试；`MemoryMonitorConfig` 的字段与默认值不变。

## Open Questions

- 生成 `D:\Projects\CodeAgentContracts\target\local-package` 的命令两仓都没有跟踪，实现阶段需确认其做法，再决定新 crate 进入联调包的方式。
- Linux 与 macOS 读取器的组件测试需要在对应系统上运行并记录结果。
- 架构逻辑视图与清单 `ssot` 字段的登记待架构负责人确认后更新。
- `libc` 0.2 是否已提供 macOS 所需类型（`xsw_usage`、`proc_pidinfo`）需在实现时核对；缺失时按 D1-4 手写。
- 会话操作的 `OperationKind` 尚未定义；定义后需更新 `is_session_operation` 并移除对应的 `// STUB` 标记。
- 导出作用域名目前由宿主传入的 Meter 决定（`codeagent`），设计期望登记在注册表，待 EL-O05 设计时统一（与配套变更的 Open Question 相同）。

## Test Design

### 测试策略

- 单元测试: `tests/unit/<源模块路径>/tests.rs`，经源模块 `#[cfg(test)] #[path]` 挂接；覆盖采集器、存储单元、活跃会话计数、采样循环、配置校验、procfs 解析与指标回调。
- 集成测试: `tests/plugin.rs`（插件生命周期）、`tests/sampling_service.rs`（公开存储 API）、`tests/export.rs`（真实 ITF-I16 组件下的登记与导出）、`tests/contract.rs`、`tests/catalog.rs`、`tests/platform.rs`。
- 契约与注册表测试: 契约 crate 的 `tests/contract.rs` 与 `observability-service-contracts` 的 `tests/registry.rs`。
- 测试文件别名：`T-PL` = `tests/plugin/memory_sampling.rs`，`T-EXP` = `tests/export.rs`，`T-MET` = `tests/unit/plugin/metrics/tests.rs`，`T-TASK` = `tests/unit/plugin/task/tests.rs`，`T-CFG` = `tests/unit/plugin/config/tests.rs`，`T-ENV` = `tests/config_environment.rs`，`T-PLAT` = `tests/unit/platform/tests.rs`，`T-REG` = `CC\tests\registry.rs`，`T-HANDOFF` = `OS\tests\current_values.rs`；其余测试文件按 design 文件结构表。依据别名 `E` = `specs/memory-metrics-export/spec.md`，`A` = `specs/memory-monitor-assembly/spec.md`。

### Spec → Test 映射

| 行为 | 前置 | Test Function | Type | 期望值 |
|------|------|---------------|------|--------|
| 采样关闭时不采集 | 配置 `sampling_enabled=false`，挂载后查询 | `sdv_disabled_sampling_publishes_empty_service_without_reading`（T-PL） | sdv | `latest()`、`lifecycle(Startup)`、`lifecycle(Shutdown)` 均为 `None` `[MS:321]` |
| 采样关闭时读取器从未被调用 | 同上，读取 `platform::self_memory_reader()` 的 `#[cfg(test)]` 计数器 | `ut_disabled_sampling_never_constructs_a_reader` | ut（内部） | 挂载前后计数器增量为 0 `[MS:321]` |
| 采样关闭时服务仍发布 | 同上 | `sdv_disabled_sampling_publishes_empty_service_without_reading`（T-PL） | sdv | `MemorySamplingService` 可从上下文取得 `[MM:81]` |
| 启用后按间隔产生样本 | `sampling_enabled=true`、间隔 1 秒，等待 1.2 秒 | `sdv_enabled_sampling_publishes_startup_boundary_and_periodic_samples`（T-PL） | sdv | `latest()` 为 `Some`，`seq >= 1`，`self_memory.resident > 0` `[MS:74-93]` |
| 样本包含宿主机内存 | 同上且 `host_memory_enabled=true` | 同上 | sdv | `host.total >= host.available`，`incomplete` 仅因活跃会话数缺席为真 `[MS:107-114]` |
| 关闭宿主机内存采集 | `host_memory_enabled=false`，等待 1.2 秒 | `sdv_host_memory_can_be_disabled`（T-PL） | sdv | `host == None` 且 `incomplete` 不因宿主机内存为真 `[MM:143]` |
| 自身进程内存读取失败 | 替身读取器返回 `Err`，其余返回固定值 | `ut_collect_marks_missing_items_incomplete` | ut（内部） | `self_memory == None`、`incomplete == true`、`host == Some(4096, 1024)` `[MS:130]` |
| 活跃会话来源不可用 | 未注入 `OperationQueryService`，其余读取成功 | 同上 | ut（内部） | `active_sessions == None`、`incomplete == true`、`self_memory == Some` `[MM:81]` |
| 超过上限的值按读取失败处理 | 替身返回 `resident = 2^60 + 1` | `ut_values_above_limit_are_absent` | ut（内部） | `self_memory == None` `[MS:134]` |
| 上限值本身可接受 | 替身返回 `resident = 2^60` | 同上 | ut（内部） | `self_memory == Some(resident == 2^60)` `[MS:344]` |
| 零值被接受 | 替身返回 `resident = 0` | `ut_zero_and_max_values_follow_the_limit` | ut（内部） | `self_memory == Some(resident == 0)` `[MS:344]` |
| 激活时采集一次启动边界点 | 启用采样，挂载后等待 2.2 秒 | `sdv_enabled_sampling_publishes_startup_boundary_and_periodic_samples`（T-PL） | sdv | `lifecycle(Startup)` 为 `Some(trigger == Startup)`，`taken_at` 在第二次查询时不变 `[MS:99]` |
| 退役时采集一次退出边界点 | 启用采样，挂载后停用 | `sdv_retirement_collects_shutdown_boundary_once_and_rejects_queries`（T-PL） | sdv | `plugin.store().lifecycle(Shutdown)` 为 `Some(trigger == Shutdown)`；停用后服务查询返回 `None` `[MS:100]` |
| 退出边界点运行时长不小于启动边界点 | 同上 | 同上 | sdv | `shutdown.uptime_seconds >= startup.uptime_seconds`，两者均为 `Some` `[MR:435]` |
| 进程启动时刻不可用时运行时长缺席 | 注入的进程启动时刻为 `Err` | `ut_lifecycle_uptime_absent_when_start_unknown_or_in_future` | ut（内部） | `uptime_seconds == None`，`self_memory == Some` `[MR:136]` |
| 时钟回拨时运行时长缺席 | 注入的进程启动时刻晚于 `taken_at` | 同上 | ut（内部） | `uptime_seconds == None` |
| 超过时限后的数据项缺席 | 替身自身内存读取器休眠 20 毫秒，`collect_timeout = 1 毫秒` | `ut_items_after_deadline_are_absent` | ut（内部） | `self_memory == Some`、`host == None`、`active_sessions == None`、`incomplete == true` `[MS:100]` |
| 时限为零时全部缺席 | `collect_timeout = 0` | `ut_zero_deadline_leaves_every_item_absent` | ut（内部） | 三项均为 `None`，`incomplete == true` `[MS:100]` |
| 首次 panic 后继续采样 | 替身读取器第 1 次 panic、第 2 次成功 | `ut_single_panic_is_rebuilt` | ut（内部） | 第 2 次样本已写入，`sampling_status() == Active` `[MS:132]` |
| 再次 panic 后停用采样 | 替身读取器连续 2 次 panic | `ut_second_panic_disables_sampling` | ut（内部） | 之后不再调用读取器，`sampling_status() == Disabled` `[MS:132]` |
| 边界点采集 panic 不影响激活 | 边界点采集用的采集器 panic | `ut_boundary_panic_leaves_boundary_absent` | ut（内部） | `collect_boundary` 返回 `None` `[MR:105]` |
| 无样本时最新样本为空 | 新建存储 | `sdv_latest_is_empty_before_any_sample` | sdv | `latest() == None` `[MM:85]` |
| 最新样本取序号最大者 | 写入 `seq=1`、`seq=2` | `sdv_latest_returns_highest_sequence` | sdv | `latest().seq == 2` `[MM:85]` |
| 时间段查询按采集顺序返回 | 写入 `taken_at` 为 10s、20s、30s 的三条样本，查询 `[15s, 35s)` | `sdv_recent_returns_samples_inside_range_in_sequence_order` | sdv | 返回 `seq` 为 `[2, 3]` `[MM:86]` |
| 起止颠倒的范围返回空 | 查询 `[30s, 10s)` | `sdv_recent_rejects_inverted_range_as_empty` | sdv | 返回空列表 `[MM:86]` |
| 范围端点左闭右开 | 写入 `taken_at` 为 10s、20s 的两条样本，查询 `[10s, 20s)` | `sdv_recent_range_is_start_inclusive_end_exclusive` | sdv | 只返回 `seq == 1` `[MM:86]` |
| 边界点未采集时为空 | 新建存储 | `sdv_lifecycle_is_empty_until_collected` | sdv | `lifecycle(Startup) == None`、`lifecycle(Shutdown) == None` `[MM:87]` |
| 边界点采集后可查询 | 写入 `Startup` 边界点 | 同上 | sdv | `lifecycle(Startup) == Some(trigger == Startup)`，`lifecycle(Shutdown) == None` `[MM:87]` |
| 超过 120 条只保留最新 120 条 | 写入 121 条周期样本 | `sdv_history_keeps_only_the_latest_120_samples` | sdv | `recent(全时段)` 长度 120，最小 `seq == 2` `[MS:122]` |
| 退役后停止接纳查询 | 启用采样，挂载后停用 | `sdv_retirement_collects_shutdown_boundary_once_and_rejects_queries`（T-PL） | sdv | 服务 `latest()` 返回 `None`；`plugin.store().latest()` 仍为 `Some` `[MM:120]` |
| 重新挂载后样本为空 | 旧实例停用后以新实例重新挂载，新实例尚未采样 | `sdv_remount_uses_a_fresh_store`（T-PL） | sdv | 新实例 `store().latest() == None`；旧实例 `store().latest()` 仍为 `Some` `[MM:120]` |
| 序号达到上限时饱和 | 写入 `seq = u64::MAX` 后再写一条 | `ut_seq_saturates_at_max` | ut（内部） | 新样本 `seq == u64::MAX` `[MS:122]` |
| 默认配置等于设计值 | `MemoryMonitorConfig::default()` | `ut_default_config_matches_design`（T-CFG） | ut（内部） | `sampling_enabled == false`、`sampling_interval == 30s`、`host_memory_enabled == false`（宿主机内存默认关闭为用户决策） `[MM:139-143]` |
| 设置采样开关后启用采样 | 三个变量均未设置，仅把 `…SAMPLING_ENABLED` 的进程内临时值写为 `true`，挂载插件 | `sdv_sampling_switch_enables_sampling`（T-ENV） | sdv | 挂载后启动边界点存在 `[MM:141]` |
| 采样间隔取环境变量的值 | `…SAMPLING_ENABLED` 为 `true`，`…SAMPLING_INTERVAL_SECONDS` 为 `1` | `sdv_interval_variable_controls_the_period`（T-ENV） | sdv | 挂载后 1.2 秒内出现序号不小于 1 的周期样本 `[MM:142]` |
| 宿主机内存开关取环境变量的值 | 采样开关为 `true`，间隔为 `1`，`…HOST_MEMORY_ENABLED` 为 `true` | `sdv_host_memory_variable_enables_host_read`（T-ENV） | sdv | 周期样本的 `host` 为 `Some` `[MM:143]` |
| 非法的采样间隔导致启动失败 | `…SAMPLING_INTERVAL_SECONDS` 分别为 `61`、`abc`、`0` | `sdv_invalid_interval_variable_fails_activation`（T-ENV） | sdv | `Factory.activate` 均返回错误 `[MM:142]` |
| 非法的开关取值导致启动失败 | `…SAMPLING_ENABLED` 为 `yes` | `sdv_invalid_switch_variable_fails_activation`（T-ENV） | sdv | `Factory.activate` 返回错误 `[A]` |
| 开关的合法取值全部识别 | `parse_switch` 依次接收 `true`、`1`、`false`、`0`、`yes`、空串 | `ut_switch_values_are_parsed_strictly`（T-CFG） | ut（内部） | 依次为 `Some(true)`、`Some(true)`、`Some(false)`、`Some(false)`、`None`、`None` `[A]` |
| 间隔的合法边界经环境变量接受 | `…SAMPLING_INTERVAL_SECONDS` 分别为 `1`、`60` | `ut_interval_variable_boundaries_are_accepted`（T-CFG） | ut（内部） | 解析为 `1s`、`60s` `[MM:142]` |
| 间隔 1 秒与 60 秒可接受 | `sampling_interval` 取 `1s`、`60s` | `sdv_interval_boundaries_are_accepted`（T-PL） | sdv | `LightweightMemoryMonitorPlugin.prepare` 两次均返回 `Ok` `[MM:142]` |
| 小于 1 秒被拒绝 | `sampling_interval = 999ms` | `sdv_interval_below_one_second_is_rejected`（T-PL） | sdv | `prepare` 返回 `Err(ConfigError::IntervalOutOfRange)` `[MM:142]` |
| 大于 60 秒被拒绝 | `sampling_interval = 60s + 1ms` | `sdv_interval_above_sixty_seconds_is_rejected`（T-PL） | sdv | 同上 `[MM:142]` |
| 插件已登记到清单 | 重新生成 catalog 后 | `sdv_descriptor_is_delivered_in_observability_domain` | sdv | `DESCRIPTOR.delivered == true`、`domain == "observability"`、`crate_name == Some("codeagent_plugin_lightweight_memory_monitor")` `[contracts/core-plugins.json:10-16]` |
| 注册表登记自观测计数与内存监控指标 | 读取改动后的 `metrics.json` | `sdv_registry_registers_seven_memory_gauges`（T-REG） | sdv | 7 个内存监控条目的 `name`、`kind=observable_gauge`、`number`、`unit`、`dimensions` 与 D1-10 的表逐项一致，两项自观测计数保持不变 `[MR:219-227]` |
| 注册表登记 4 个属性 | 读取改动后的 `attributes.json` | `sdv_registry_registers_four_dimension_attributes`（T-REG） | sdv | 4 个属性的 `usage=dimension`、`type=enum`、`values` 与 D1-10 的表逐项一致；`role` 的取值恰为 `server`、`headless` `[MR:229-236]` |
| 注册表版本升为 1.1 | 读取两个注册表文件与生成物 | `sdv_generated_version_and_other_value`（T-REG） | sdv | 两个文件的 `version` 与 `REGISTRY_VERSION` 均为 `1.1`，保留值仍为 `other` `[E]` |
| 生成物与注册表一致 | 重新生成后运行注册表测试 | `sdv_generated_code_matches_registry`（T-REG） | sdv | 逐字节比较通过 `[CV:140-141]` |
| 生成标识可取得定义 | `MetricId::CodeagentProcessUptimeSeconds.definition()` | `sdv_metric_id_resolves_memory_definitions`（T-REG） | sdv | `name` 为 `codeagent.process.uptime.seconds`，`kind` 为 `ObservableGauge`，`number` 为 `F64`，`unit` 为 `s`，`dimensions` 含 3 个属性 `[E]` |
| 属性标识覆盖四个属性 | 遍历 `AttributeId::ALL` | `sdv_attribute_id_covers_four_attributes`（T-REG） | sdv | 恰为 `MemoryType`、`Runtime`、`Role`、`Trigger`，顺序与注册表一致 `[E]` |
| 由标识取得自观测计数定义（沿用） | `MetricId::ObsSubscriberError.definition()` | `sdv_metric_id_resolves_subscriber_error_definition`（T-REG） | sdv | `name` 为 `obs.subscriber.error`，`kind` 为 `Counter`，`number` 为 `U64`，`unit` 为 `{error}`，`dimensions` 为空 `[E]` |
| 由标识取得另一项计数定义（沿用） | `MetricId::ObsSchemaViolation.definition()` | `sdv_metric_id_resolves_schema_violation_definition`（T-REG） | sdv | `name` 为 `obs.schema.violation`，`kind` 为 `Counter`，`number` 为 `U64`，`unit` 为 `{violation}`，`dimensions` 为空 `[E]` |
| 采样启用时登记 7 项回调 | 挂载 `CurrentValuesPlugin`（测试 Meter）与本插件，采样启用，读取登记前后 `stats().live_registrations` | `sdv_sampling_enables_seven_gauge_registrations`（T-EXP） | sdv | 登记数增量为 7 `[MR:146]` |
| 采样关闭时不登记 | 同上但用默认配置 | `sdv_disabled_sampling_registers_no_metric`（T-EXP） | sdv | 登记数增量为 0 `[MM:141]` |
| 最新样本导出周期数据点 | Windows：采样启用并已有最新样本，`collect()` 一次 | `sdv_periodic_points_follow_the_platform_table`（T-EXP） | sdv | `codeagent.process.memory.bytes` 3 个点（`memory_type` 为 `rss`、`peak_rss`、`virtual`，`runtime=rust`，`role=server`），`codeagent.process.memory.page_faults` 1 个数据点 `[MR:249-253]` |
| 样本不存在时不出点 | 采样启用、尚无样本，`collect()` 一次 | `sdv_no_points_before_the_first_sample`（T-EXP） | sdv | 7 项指标均无数据点 `[MR:273]` |
| 样本字段缺席时不出对应点 | 记录型观察接口，最新样本 `active_sessions == None` | `ut_missing_sample_fields_produce_no_points`（T-MET） | ut（内部） | R2 没有提交任何点，R1 提交 3 个点 `[MR:265-274]` |
| 缺页次数汇总为一个值 | 最新样本 `faults_minor=5`、`faults_major=1`、`faults_total=6` | `ut_fault_total_is_exported_as_one_point`（T-MET） | ut（内部） | R3 提交 1 个值为 6 的点，不提交分类型的点 `[MR:252-253]` |
| Linux 缺页总数等于分项之和 | procfs 文本中 `minflt` 为 5、`majflt` 为 1 | `ut_linux_fault_total_is_the_sum_of_parts`（T-PLAT） | ut（内部） | 解析出的 `faults_total` 为 6，`faults_minor`、`faults_major` 分别为 5、1 `[MS:110]` |
| 分项缺失时缺页总数缺席 | procfs 文本中 `majflt` 无法解析 | 同上 | ut（内部） | `faults_total` 为 `None` |
| `role` 取值跟随启动方式 | `LaunchMode::NonInteractiveCli`、`LaunchMode::Interactive` 各调用一次 `role_for` | `ut_role_follows_the_launch_mode`（T-MET） | ut（内部） | 分别为 `headless`、`server` `[E]` |
| 交互式启动的角色为 server | 挂载 `LaunchContextService::for_mode(Interactive)`，采样启用并已有最新样本，`collect()` 一次 | `sdv_periodic_points_follow_the_platform_table`（T-EXP） | sdv | 数据点的 `role` 为 `server` `[E]` |
| 非交互启动的角色为 headless | 挂载 `LaunchContextService::for_mode(NonInteractiveCli)`，其余同上 | `sdv_exported_role_is_headless_for_non_interactive_cli`（T-EXP） | sdv | 数据点的 `role` 为 `headless` `[E]` |
| 启动边界点只导出一次 | 启动边界点已采集，`collect()` 两次 | `sdv_startup_boundary_is_exported_once`（T-EXP） | sdv | 第一次采集 4 项边界点指标各有点且 `trigger=startup`；第二次采集 4 项均无点 `[MR:433]` |
| 退出边界点在退役前导出一次 | 已有过一次采集，停用插件后读回测试 Meter 的采集结果 | `sdv_shutdown_boundary_is_exported_before_retirement`（T-EXP） | sdv | 采集结果含 `trigger=shutdown` 的点；`codeagent.process.uptime.seconds` 的退出值不小于启动值 `[MR:433-435]` |
| 没有导出读取时退役不等待 | `CurrentValuesPlugin` 配置为 `None`（无 Meter），采样间隔 30 秒，停用插件 | `sdv_retirement_does_not_wait_without_export_meter`（T-EXP） | sdv | 停用在 2 秒内完成 `[MM:119]` |
| 等待导出读取超过上限时放弃 | 已有导出读取，退出边界点未被任何回调读取，等待上限设为 50 毫秒 | `ut_wait_for_export_gives_up_at_the_limit`（T-TASK） | ut（内部） | `wait_for_export` 在上限后返回 `false`，退出边界点仍保留 `[MR:123]` |
| 登记被拒绝时插件不启动 | 以返回 `Err(Capacity)` 的 `CurrentValues` 替身发布服务，采样启用 | `sdv_rejected_registration_fails_activation`（T-PL） | sdv | `Factory.activate` 返回错误 `[MR:134]` |
| 登记随退役撤销 | 登记后停用插件，读取 `stats().live_registrations` | `sdv_registrations_are_revoked_on_retirement`（T-EXP） | sdv | 登记数回到登记前的值 `[MR:123]` |
| 交接项：公开接口的登记—导出—撤销 | 在挂载的测试插件内登记 `MetricId::CodeagentProcessSessionsActive` | `sdv_observable_gauge_registers_exports_and_revokes`（T-HANDOFF） | sdv | 登记后采集读到数据点，卸载后再采集读不到 `[CV:276-278]` |

## Review Focus

1. **平台返回 0 或极大值**：`resident = 0` 被接受为 `Some(0)`（设计只规定上限），`2^60` 接受、`2^60 + 1` 缺席；由 `ut_values_above_limit_are_absent` 与 `ut_zero_and_max_values_follow_the_limit` 覆盖（`tests/unit/collector/tests.rs`，归属任务 4.1）。
2. **系统时钟回拨**：`taken_at` 早于进程启动时刻时运行时长缺席而不是负数，样本仍保存；由 `ut_lifecycle_uptime_absent_when_start_unknown_or_in_future` 覆盖（归属任务 4.1）。
3. **开关环境变量的各种写法**：`TRUE`、` true `、`on`、`yes`、空串都不是合法取值，插件启动失败而不是当作开启或关闭；只有 `true`、`false`、`1`、`0` 被接受；由 `ut_switch_values_are_parsed_strictly` 与 `sdv_invalid_switch_variable_fails_activation` 覆盖（归属任务 6.1、7.4）。
4. **读取器在边界点采集时 panic**：边界点缺席，插件仍激活；由 `ut_boundary_panic_leaves_boundary_absent` 覆盖（归属任务 6.6）。
5. **Linux 缺页总数的计算**：汇总值等于次要与重要缺页之和；任一缺失时总数缺席，而不是把另一项当作总数；由 `ut_linux_fault_total_is_the_sum_of_parts` 覆盖（`tests/unit/platform/tests.rs`，归属任务 3.1）。
