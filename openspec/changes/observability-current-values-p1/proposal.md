# Proposal

## Why

Core 目前没有承载 ITF-I16「当前值登记」的服务：排队长度、积压这类没有“操作结束”的当前值无法成为指标。《可观测模块设计》规定这类当前值由所属模块经 ITF-I16 登记 OTel 异步仪表的回调，名字与维度须已在契约注册表登记，每个导出周期读取一次。现有 `observability_service` 只有操作记录与工具/存储遥测三个组件，不依赖 OTel，契约仓也没有指标注册表。活跃变更 `observability-lightweight-memory-monitor-p1` 把其 P2 的指标登记留给“另立变更承接”，本变更补上它依赖的接口与注册表。

## What Changes

- 契约仓 CodeAgentContracts：新增契约注册表的指标子集 `contracts/registry/metrics.json` 与 `contracts/registry/attributes.json`，由 `observability-service-contracts` 的测试内生成器生成 Rust 标识与定义表，并逐字节核对生成物；新增 ITF-I16 契约——当前值登记服务槽 `CurrentValueRegistrationService`（服务名 `codeagent.observability.currentvalues`）、回调观察接口、登记句柄、错误与统计类型。
- Core 插件 `observability-service` 新增组件 `CurrentValuesPlugin`：按注册表校验登记请求，把登记绑定为调用方 Fiber 的 effect，在每个导出周期调用回调并把数据点交给 OTel 异步仪表（Observable Gauge、Observable UpDownCounter）；回调出错或 panic 时本周期不出该点并计数；维度取值越界时归入 `other` 并计数；OTLP 关闭时不导出但照常接纳登记。
- bootstrap 把它已有的导出 Meter 作为可选挂载输入，在运行时装配链开头挂载该组件。
- 不包含：ITF-I11 插件层运行时登记、EL-O05 投递核心、bootstrap 现有指标向 ITF-I16 的迁移，以及任何使用方接入。

## Capabilities

### New Capabilities

- `observability-metric-registry`: 契约注册表的指标子集。指标与维度属性以 JSON 文件为唯一来源，生成 Rust 标识与定义表，生成物与注册表逐字节一致；生成器拒绝不合法的注册表；注册表带版本。
- `current-value-registration`: 当前值登记服务。登记 Observable Gauge 与 Observable UpDownCounter 的回调，条目与维度须已在注册表登记；登记是调用方 Fiber 的 effect，卸载时撤销，也可显式撤销；登记项有上限；提供方退役后拒绝登记。
- `current-value-collection`: 当前值的采集与导出。每个导出周期调用一次回调；回调出错、panic 或数据点不合规时本周期不出该点并计数；维度取值越界归入 `other`；自观测计数经导出 Meter 导出；统计可读取。
- `current-value-assembly`: 组件在 Core 中的装配。bootstrap 以可选的导出 Meter 挂载组件，组件先于其他运行时插件就位。

### Modified Capabilities

无。

## Impact

- **跨仓依赖**：契约与注册表位于 CodeAgentContracts（同级检出 `D:\Projects\CodeAgentContracts`）。开发期间 Core 通过根 `Cargo.toml` 的临时 `[patch]` 指向该检出，提交前移除；最终状态依赖契约仓默认分支合入后 `cargo update` 刷新 `Cargo.lock`。`observability-service-contracts` 版本由 0.2.0 升为 0.3.0（纯新增）。
- **代码**：契约仓 `crates/observability-service-contracts` 新增 `registry`、`current_values` 模块、服务槽、生成器与测试；Core 插件 crate 新增 `current_values` 业务模块与 `CurrentValuesPlugin` 组件；`crates/core/bootstrap/src/observability.rs` 暴露导出 Meter，`crates/core/bootstrap/src/service/startup.rs` 增加一处挂载。
- **依赖**：插件 crate 新增对 `opentelemetry` 0.31（仅 `metrics` 特性，API 包）的生产依赖，与 `crates/core/plugins/infrastructure/fs` 的声明一致；测试新增 `opentelemetry_sdk` 0.31 的开发依赖（`metrics` 与 `experimental_metrics_custom_reader` 特性，用于手动采集）。两者均已在 `Cargo.lock`，不新增第三方依赖种类；`Project Brain unavailable`，无 DeepRust 替代可查。
- **行为**：OTLP 未启用时没有新增导出，登记照常被接纳；OTLP 启用时新增两项自观测计数 `obs.subscriber.error`、`obs.schema.violation`，现有指标不变。不改 HTTP 接口、事件与持久化格式，不写文件，不新增日志。
- **运行时配置**：无。导出周期沿用 bootstrap 现有 OTel 周期导出的配置。
- **与架构的偏差**：架构把指标周期导出归属 EL-O05 投递核心并建在导出器 Fiber 的 effect 里；Core 尚未实现 EL-O05，本变更复用 bootstrap 现有的 OTel SDK 周期导出，待 EL-O05 实现时迁移。
- **关联活跃变更**：`observability-lightweight-memory-monitor-p1`（尚未开始）的 P2 将消费本接口并向注册表登记它的 7 项 Observable Gauge；两边的改动文件不重叠。
