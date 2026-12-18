# Design

## Context

动机见 proposal.md 的 Why。当前状态与约束（路径别名：`OAD` = `D:\Projects\CodeAgentDesign\function_spec\内核\observability\模块设计.md`，`MEC`/`OVD` = 同目录 `observability_service\mechanisms.md` / `overview.md`，`OSD` = 同目录 `observability_service.md`；`OTEL-API` = `C:\Users\Yangchenyu\.cargo\registry\src\mirrors.aliyun.com-0671735e7cc7f5e7\opentelemetry-0.31.0\src`，`OTEL-SDK` = 同目录 `opentelemetry_sdk-0.31.0\src`；`CORDIS` = `D:\Projects\CodeAgent-Cordis\crates\cordis-rs\src`；`CONTRACTS` = `D:\Projects\CodeAgentContracts`）：

- ITF-I16 的语义只在架构里定义，没有可逐行对照的 LLD：登记 OTel 异步仪表（Observable Gauge、Observable UpDownCounter）的回调，名字与维度须已在注册表登记，每个导出周期调用一次，回调只读内存、出错时本周期不出该点并计数，登记是调用方 Fiber 的 effect（`OAD:2136`、`OAD:1667-1679`、`OAD:4651-4654`）。维度只能取标为「维度」的属性，取值超出登记范围时归入「其他」并计数（`OAD:4673-4679`）。登记项上限 4096/插件（`MEC:121`）。自观测计数名 `obs.subscriber.error`、`obs.schema.violation` 出自 `OVD:115`。
- Core 现状：`observability_service` 只有 `OperationRecordsPlugin`、`StorageTelemetryPlugin`、`ToolTelemetryPlugin` 三个组件，crate 不依赖 OTel。OTLP 由 bootstrap 初始化（`crates/core/bootstrap/src/observability.rs:98-113`），导出周期是 SDK `PeriodicReader` 的 30 秒周期（`crates/core/bootstrap/src/observability/providers.rs:84-91`）；`Observability` 不暴露 Meter（`observability.rs:42-47`），本地变量 `meter` 在 `observability.rs:100` 之后未被保存。插件经 `BuiltinRuntime::mount_service::<_, S>(plugin, config)` 挂载（`crates/core/bootstrap/src/service/startup.rs:435-472`）。
- bootstrap 持有导出路径不在任何目标设计之内。bootstrap 的目标设计（`D:\Projects\CodeAgentDesign\function_spec\内核\公共设计\bootstrap.md`，下称 `BOOT`，v0.11，2026-12-14）规定它“只组装，不实现”（`BOOT:24`），只把“遥测出口”列为宿主扩展点（`BOOT:133`），其差距与迁移表（第 8 章）没有列出遥测导出；可观测架构则把导出归 EL-O05，并在实施计划中排为 W6，前置的契约注册表初版（W1）与记录流（W4）尚未实现（`OAD:3737-3742`）。提交历史显示，bootstrap 的导出代码随仓库初始骨架进入（2026-11-24，提交 `f1088ce0e`），早于可观测目标设计成文。它目前有多个生产方：bootstrap 自身的事件连接、轮次、存储、工具、模型流、HTTP 六组指标，`turn.run` 与 `http.request` 两个 span，以及日志目标为 `codeagent_observability` 的记录（bootstrap 与 `fs`、`identity-and-credentials`、`runtime-diagnostics`、`http-server` 四个插件）；`fs` 插件另经全局 Meter Provider 使用它（`crates/core/plugins/infrastructure/fs/src/file_system/metrics.rs:17`）。
- OTel 0.31 事实（已核对源码）：异步仪表句柄是零大小类型，SDK 没有基于 Drop 的回调注销——回调在 `build()` 时被移入 pipeline，直到 Provider 与全部 `Meter` 句柄释放前每次采集都会被调用（`OTEL-SDK\metrics\meter.rs:253-279`、`OTEL-SDK\metrics\pipeline.rs:50-59`）。采集在持有 pipeline 互斥锁期间依次执行全部回调（`OTEL-SDK\metrics\pipeline.rs:103-115`），新建仪表要取同一把锁（`pipeline.rs:76-80`）。同名、同单位、同描述、同类型、同数值类型的仪表共享一个聚合流，相同属性集下后一次 observe 覆盖前一次（`OTEL-SDK\metrics\pipeline.rs:382-394`）。Gauge 每个周期只输出本周期 observe 过的属性集（`pipeline.rs:136-170`、`pipeline.rs:521`）。构造方法为 `Meter::{u64,i64,f64}_observable_gauge` 与 `Meter::i64_observable_up_down_counter`（`OTEL-API\metrics\meter.rs:378-450`），回调形参为 `&dyn AsyncInstrument<M>`，提交用 `observe(measurement, attributes)`（`OTEL-API\metrics\instruments\mod.rs:19-25,296-302`）。`ManualReader` 只在 SDK 特性 `experimental_metrics_custom_reader` 下提供。
- Cordis 事实：`ServiceRef::call` 把调用方的 `&Context` 交给被调方法（`CORDIS\service\call.rs:138-145`）。`effect` 与 `effect_named` 只存在于 `PluginRunContext` 上（`CORDIS\sdk\primitives.rs:88-168`），那是插件自己被挂载时才有的上下文，登记服务拿不到调用方的 `PluginRunContext`，不能用它们把 effect 挂到调用方 Fiber 上。从调用方的 `Context` 出发的路径是：`Context::fiber()` 取得调用方的 Fiber 句柄，对没有 Fiber 的根上下文返回 `None`（`CORDIS\context.rs:126-131`）；`FiberHandle::effect_scope()` 取得该 Fiber 的 effect 作用域（`CORDIS\lifecycle\effects.rs:93-96`）；`FiberEffectScope::defer(label, cleanup)` 登记该 Fiber 卸载时执行的清理（`CORDIS\lifecycle\effects.rs:36-52`）。`FiberHandle::plugin_identity()` 给出插件身份（`CORDIS\lifecycle\handle.rs:167`）。
- 契约仓事实：仓内“JSON 唯一来源 + 生成物 + 逐字节核对”的既有做法是 `boundary-wire` 的 `tests/support/codegen.rs` 与 `tests/contract.rs:10-23`（带 `BOUNDARY_WRITE=1` 重写生成物），README 的门禁只有 `cargo fmt --check`、`cargo check`、`cargo test --workspace --locked`。契约仓没有任何 `registry/` 目录。`observability-service-contracts` 现有服务槽写法见 `CONTRACTS\crates\observability-service-contracts\src\services\operations.rs:35-55`。
- PB-A 不可用（`Project Brain unavailable`），无 DeepRust 替代可查。

### 横切约定

策略: 自主设计
参考源: 无

- 交付范围：契约仓的注册表指标子集与 ITF-I16 契约；Core 的当前值登记组件与 bootstrap 装配。不做 ITF-I11、EL-O05，不迁移 bootstrap 现有指标，不接入任何使用方。
- 导出周期复用 bootstrap 现有的 OTel SDK 周期导出。这是过渡安排，同时偏离两份目标设计：可观测架构把周期导出与 OTLP 连接归属 EL-O05，并建在导出器 Fiber 的 effect 里（`OAD:4766,4773,4777`）；bootstrap 的目标设计规定它“只组装，不实现”（`BOOT:24`）。本变更不消除这一偏差，也不扩大它：组件不自行建立连接，只使用 bootstrap 传入的 Meter；偏差列为待迁移项（见 Migration Plan）。
- 登记语义：登记是调用方 Fiber 的 effect，调用方卸载时撤销；回调在采集线程同步执行，提供方不在回调执行期间持有任何锁；回调返回错误或 panic 时丢弃该登记本周期全部数据点并计数（`OAD:4653-4654`）。
- 数值类型：Observable Gauge 支持 `u64`、`i64`、`f64`；Observable UpDownCounter 只支持 `i64`（SDK 没有-u64 的 up/down 构造方法，`OTEL-API\metrics\meter.rs:378-383`）。
- 上限：每插件 4096 项（`MEC:121`）、每代次 65536 项、单次回调 1024 个数据点（后两项为本设计取值）。
- 维度取值越界归入保留值 `other` 并计入违规（`OAD:4677-4678`）；属性 `usage` 的三种取值 `dimension`、`detail`、`local_only` 来自 `OAD:4673-4675`，本变更只有 `dimension` 可被条目引用。
- 注册表初版只登记本变更自己产出的两项自观测计数；维度属性表初版为空。Observable 两类登记路径通过夹具指标定义在内部测试中验证；公开接口上的“登记成功—导出—撤销”用例待首个真实 Observable 条目登记时补充（见 Open Questions）。
- 生产代码遵守编码契约：不使用 `unwrap`/`expect`/`panic!`/`unreachable!`、未检查下标、可能溢出的算术；容量先校验再分配，数据点缓冲用 `try_reserve`；不写 `unsafe`；未完整实现处标 `// STUB(...)`。
- 日志：本变更不新增任何日志。登记被拒绝以错误返回调用方；回调失败只计数（`OAD:2287`、内存监控设计「回调出错不写日志」）。
- 测试布局遵守两仓规则：单元测试放 `tests/unit/`，按源模块相对路径组织，经源模块的 `#[cfg(test)]` 与 `#[path]` 挂接；集成测试入口 `tests/<snake_case>.rs`；测试函数前缀 `ut_`/`sdv_`，注释全英文，pub 项有 `///`。
- 依赖边界：插件只依赖 `cordis-plugin-sdk`（Cordis 侧）与契约 crate；OTel 只引入 API 包 `opentelemetry`（`metrics` 特性），与 `crates/core/plugins/infrastructure/fs/Cargo.toml:33-36` 一致。契约 crate 不依赖 OTel。知识路由中“必须使用 ylong_runtime”的规则来自 DeepRust 栈，不适用于本仓；本仓使用 tokio。

### 知识路由

tags: [async]
routed_skills: [rust-async]

## Goals / Non-Goals

**Goals:**

- 契约仓提供注册表指标子集（JSON 唯一来源、生成物、逐字节核对）与 ITF-I16 契约类型。
- Core 提供当前值登记组件：校验、effect 绑定、每个导出周期采集、出错隔离与计数，OTLP 关闭时零导出。
- bootstrap 以可选的导出 Meter 装配组件。
- 两类仪表、三种 Gauge 数值类型、维度校验、上限、撤销与退役都有可区分对错的测试。

**Non-Goals:**

- 不实现 ITF-I11 插件层运行时登记与 EL-O05 投递核心。
- 不迁移 bootstrap 的异步仪表，不接入内存监控 P2。
- 不提供本机查询接口；统计只经服务方法读取。
- 不定义导出作用域名的注册表登记方式；作用域由宿主传入的 Meter 决定。

## Decisions

### 文件结构

| 文件 | 职责 | 依据 | 归属任务 |
|---|---|---|---|
| `CONTRACTS\contracts\registry\metrics.json` | 内核层指标登记（唯一来源） | `specs/observability-metric-registry/spec.md:5-17` | 1 |
| `CONTRACTS\contracts\registry\attributes.json` | 维度属性登记（唯一来源） | `specs/observability-metric-registry/spec.md:5-17` | 1 |
| `CONTRACTS\crates\observability-service-contracts\tests\support\registry_codegen.rs` | 注册表生成器：读取、校验、渲染生成物 | `CONTRACTS\crates\boundary-wire\tests\support\codegen.rs:19-31,94` | 1 |
| `CONTRACTS\crates\observability-service-contracts\tests\support\mod.rs` | 测试辅助：仓根相对路径 | `CONTRACTS\crates\boundary-wire\tests\support\mod.rs:10-16` | 1 |
| `CONTRACTS\crates\observability-service-contracts\tests\registry.rs` | 逐字节核对与生成器校验测试 | `CONTRACTS\crates\boundary-wire\tests\contract.rs:10-23` | 1 |
| `CONTRACTS\crates\observability-service-contracts\src\registry\generated.rs` | 生成物：版本、`MetricId`、`AttributeId`、定义表、保留值 | `tests/support/registry_codegen.rs::generate` | 1 |
| `CONTRACTS\crates\observability-service-contracts\src\registry\mod.rs` | 定义类型 `InstrumentKind`、`NumberType`、`AttributeUsage`、`MetricDefinition`、`AttributeDefinition` 与查找函数 | `specs/observability-metric-registry/spec.md:61-78` | 1 |
| `CONTRACTS\crates\observability-service-contracts\src\current_values.rs` | ITF-I16 领域类型：`CurrentValue`、`AttributeValue`、`ValueObserver`、回调类型、错误、`Registration`、`CurrentValueStats`、`CurrentValues` trait | `specs/current-value-registration/spec.md:8-110` | 1 |
| `CONTRACTS\crates\observability-service-contracts\src\services\current_values.rs` | 服务槽 `CurrentValueRegistrationService` | `CONTRACTS\crates\observability-service-contracts\src\services\operations.rs:35-55` | 1 |
| `CONTRACTS\crates\observability-service-contracts\src\services\mod.rs`、`src\lib.rs`、`Cargo.toml` | 模块声明、再导出、版本 0.3.0 | `CONTRACTS\crates\observability-service-contracts\src\lib.rs:1-7`、`Cargo.toml:1-14` | 1 |
| `CONTRACTS\CHANGELOG.md` | 待发布条目 | `CONTRACTS\CHANGELOG.md:3-5` | 1 |
| `crates/core/plugins/observability/observability-service/Cargo.toml` | 新增 `opentelemetry` 生产依赖与 `opentelemetry_sdk` 开发依赖 | `crates/core/plugins/infrastructure/fs/Cargo.toml:33-36` | 1 |
| `crates/core/plugins/observability/observability-service/src/lib.rs`、`src\plugin.rs` | 模块声明与再导出 | `crates/core/plugins/observability/observability-service/src/lib.rs:1-9` | 1 |
| `crates/core/plugins/observability/observability-service/src/current_values/mod.rs` | `CurrentValuesCore`：登记准入顺序、effect 绑定、采集编排、可重入保护、统计 | `specs/current-value-registration/spec.md:56-110` | 1 |
| `crates/core/plugins/observability/observability-service/src/current_values/table.rs` | 登记表：槽位、按插件计数、快照、撤销、已建仪表集合 | `specs/current-value-registration/spec.md:68-92` | 1 |
| `crates/core/plugins/observability/observability-service/src/current_values/validate.rs` | 数据点缓冲：数值类型、维度数量、上限校验，`other` 归并 | `specs/current-value-collection/spec.md:48-88` | 1 |
| `crates/core/plugins/observability/observability-service/src/current_values/bridge.rs` | OTel 仪表创建、数据点转发、重复点检测、失败隔离、自观测计数器 | `specs/current-value-collection/spec.md:8-46,92-102` | 1 |
| `crates/core/plugins/observability/observability-service/src/plugin/current_values.rs` | `CurrentValuesPlugin` 与 `CurrentValues` 实现 | `crates/core/plugins/observability/observability-service/src/plugin/tool.rs:36-67` | 1 |
| `crates/core/plugins/observability/observability-service/tests\support\meter.rs` | 测试辅助：手动采集的 Provider 与数据点读取 | `specs/current-value-collection/spec.md:8-25` | 1 |
| `crates/core/plugins/observability/observability-service/tests\support\mod.rs` | 集成测试共享辅助模块的入口（Rust 模块查找要求） | `crates/core/plugins/observability/observability-service/tests\support\meter.rs` | 1 |
| `crates/core/plugins/observability/observability-service/tests\unit\current_values\tests.rs` | 核心层测试（夹具条目 + 真实 Meter + 真实调用方 Fiber） | `specs/current-value-registration/spec.md:37-110` | 1 |
| `crates/core/plugins/observability/observability-service/tests\unit\current_values\table\tests.rs` | 登记表单元测试 | `specs/current-value-registration/spec.md:85-92` | 1 |
| `crates/core/plugins/observability/observability-service/tests\unit\current_values\validate\tests.rs` | 数据点缓冲单元测试 | `specs/current-value-collection/spec.md:70-88` | 1 |
| `crates/core/plugins/observability/observability-service/tests\unit\current_values\bridge\tests.rs` | 仪表桥接单元测试 | `specs/current-value-collection/spec.md:97-102` | 1 |
| `crates/core/plugins/observability/observability-service/tests\current_values.rs` | 经公开接口的集成测试 | `specs/current-value-registration/spec.md:8-28,59-62,96-99` | 1 |
| `crates/core/plugins/observability/observability-service/tests\plugin.rs`、`tests\plugin\current_values.rs` | 生命周期套件入口与用例 | `crates/core/plugins/observability/observability-service/tests/plugin.rs:12-37` | 1 |
| `crates/core/bootstrap/src/observability.rs` | 保存并暴露导出 Meter | `crates/core/bootstrap/src/observability.rs:34,98-113` | 1 |
| `crates/core/bootstrap/src/service/startup.rs` | 在装配链开头挂载组件 | `crates/core/bootstrap/src/service/startup.rs:435-472` | 1 |
| `crates/core/bootstrap/tests\unit\service\tests\current_values.rs`、`tests\unit\service\tests.rs` | 装配后的服务可见性测试 | `specs/current-value-assembly/spec.md:8-24` | 1 |
| `crates/core/bootstrap/tests\unit\observability\tests\export_meter.rs`、`tests\unit\observability\tests.rs` | 导出 Meter 发布测试 | `crates/core/bootstrap/tests/unit/observability/event_connections/tests.rs:99-109` | 1 |
| `Cargo.toml`（仓根） | 开发期临时 `[patch]` 指向本地契约仓检出，提交前移除 | `Cargo.toml:161` | 1 |

### D1-1. 模块划分与依赖方向

契约仓的 `observability-service-contracts` 新增 `registry`（注册表定义类型与生成物）和 `current_values`（ITF-I16 领域类型）两个模块，`services::current_values` 放服务槽；契约 crate 不依赖 OTel。Core 的 `observability-service` crate 新增不依赖 Cordis 的业务模块 `current_values`（`table`、`validate`、`bridge`）和 Cordis 适配 `plugin::current_values`。数据只从登记请求流向登记表、再经采集流向 OTel 仪表；没有任何模块反向依赖插件入口。

依赖：`cordis-plugin-sdk`、`core-contracts`、`core-plugin-catalog`、`observability-service-contracts`（已有）；新增 `opentelemetry` 0.31（`default-features = false`，`features = ["metrics"]`）。开发依赖新增 `opentelemetry_sdk` 0.31（`default-features = false`，`features = ["metrics", "experimental_metrics_custom_reader"]`）。

备选“把契约放在 Core 的 `crates/core/contracts/`”被否决：仓规则要求核心插件的契约放在契约仓。备选“契约 crate 引用 OTel 类型（直接传 `Meter`）”被否决：只有可观测插件可以依赖 OTel（架构 AP-02），导出 Meter 只作为 Core 内部的挂载输入。

### D1-2. 注册表文件格式与生成物

`CONTRACTS\contracts\registry\metrics.json`：

```json
{
  "version": "1.0",
  "metrics": [
    {
      "name": "obs.subscriber.error",
      "kind": "counter",
      "number": "u64",
      "unit": "{error}",
      "description": "Registered current-value callbacks that failed in one collection cycle.",
      "dimensions": [],
      "source": "observability_service LLD overview.md 数值表：健康计数字段名"
    },
    {
      "name": "obs.schema.violation",
      "kind": "counter",
      "number": "u64",
      "unit": "{violation}",
      "description": "Data points rejected or folded for breaking registered dimension rules.",
      "dimensions": [],
      "source": "observability_service LLD overview.md 数值表：健康计数字段名"
    }
  ]
}
```

`CONTRACTS\contracts\registry\attributes.json`：`{"version": "1.0", "attributes": []}`。属性条目字段为 `name`、`usage`（`dimension` | `detail` | `local_only`）、`type`（只允许 `enum`）、`values`（非空、不重复、不含 `other`）、`description`。

生成物 `src\registry\generated.rs` 依次包含：文件头注释（说明来源与 `OBSERVABILITY_REGISTRY_WRITE=1` 重新生成方式）；`pub const REGISTRY_VERSION: &str`；`#[non_exhaustive] pub enum MetricId`（每条指标一个变体，变体名为条目名按点与下划线拆段后的大驼峰，初版为 `ObsSubscriberError`、`ObsSchemaViolation`）及 `ALL`、`definition()`、`name()`；`#[non_exhaustive] pub enum AttributeId`（初版无变体）及 `ALL`、`definition()`、`name()`；`pub const OTHER_DIMENSION_VALUE: &str = "other"`；`pub static METRICS: &[MetricDefinition]` 与 `pub static ATTRIBUTES: &[AttributeDefinition]`。`MetricDefinition` 的字段为 `name`、`kind`、`number`、`unit`、`description`、`dimensions: &'static [AttributeDefinition]`（把条目引用的属性定义内联进来，使核心层只依赖定义、不依赖标识）。

备选“生成带类型的属性键（`AttrKey<T>`）”被否决：维度值是运行时数据（`OAD:4578`），类型键挡不住越界取值，本变更只需标识与定义表。

### D1-3. 生成器与逐字节门禁

生成器放在契约 crate 的测试辅助 `tests\support\registry_codegen.rs`，照 `boundary-wire` 的做法：`load(dir: &Path) -> Registry` 读取两个 JSON（重复键、缺字段、类型不符即报错）；`generate(&Registry) -> String` 先校验再渲染，渲染顺序与内容只取决于注册表内容，保证同样的输入得到同样的字节。

校验规则与报错信息（每条都指明出问题的条目）：指标名重复 → 含该名字；指标名不匹配 `^[a-z][a-z0-9_]*(\.[a-z][a-z0-9_]*)*$` → 含该名字；`kind`×`number` 不在 D1-2 允许的组合内 → 含条目名；`dimensions` 引用不存在的属性 → 含属性名；引用的属性 `usage` 不是 `dimension` → 含属性名；枚举属性 `values` 为空、含重复或含 `other` → 含属性名。

门禁测试 `tests\registry.rs::sdv_generated_code_matches_registry`：读取注册表、生成期望文本、与 `src\registry\generated.rs` 逐字节比较；环境变量 `OBSERVABILITY_REGISTRY_WRITE` 存在时改为写回生成物。比较封装为返回 `Result<(), String>` 的函数，失败文本固定为「`src/registry/generated.rs 与 contracts/registry 不一致；带 OBSERVABILITY_REGISTRY_WRITE=1 重新生成`」，由 `sdv_stale_generated_code_is_reported` 用两段不同文本验证。契约仓启用了 git 的换行转换，检出后的工作区文件是 CRLF，而生成器输出 LF；比较前把两侧文本的行尾统一为 LF，其余字节必须一致。

备选“照 Core 的 `scripts/generate_core_plugin_catalog.py` 用 Python 生成并 `--check`”被否决（经用户确认）：契约仓的门禁只有 cargo 命令，仓内同类做法是 Rust 测试内生成加逐字节核对。

### D1-4. ITF-I16 契约形态

`src\current_values.rs` 定义：

- `CurrentValue { I64(i64), U64(u64), F64(f64) }`；`AttributeValue { Text(Cow<'static, str>) }`。
- `trait ValueObserver { fn observe(&mut self, value: CurrentValue, dimensions: &[AttributeValue]) -> Result<(), ObserveError>; }`，每次回调调用期间由提供方实现。
- `CallbackError = Box<dyn Error + Send + Sync>`；`CurrentValueCallback = Arc<dyn Fn(&mut dyn ValueObserver) -> Result<(), CallbackError> + Send + Sync>`。
- `ObserveError { Revoked, NumberTypeMismatch { expected: NumberType, actual: NumberType }, DimensionCount { expected: usize, actual: usize }, TooManyPoints }`，实现 `Error`，`Display` 为不含路径与取值的固定英文句子。
- `RegistrationError { Closed, CallerUnavailable, CallerClosing, KindMismatch { metric: &'static str, expected: InstrumentKind, requested: InstrumentKind }, UnknownDimension { metric: &'static str, attribute: &'static str }, Capacity, Reentrant }`，同样实现 `Error` 与固定句子。
- `trait Revocable: Send + Sync { fn revoke(&self); fn is_active(&self) -> bool; }` 与 `Registration`（持有 `Arc<dyn Revocable>`；`revoke(&self)` 转发；`is_active()` 转发；`Drop` 调用 `revoke`）。
- `CurrentValueStats { live_registrations: usize, rejected_registrations: u64, callback_failures: u64, schema_violations: u64 }`。
- `trait CurrentValues: Send + Sync + 'static`：`register_gauge(&self, caller: &Context, metric: MetricId, dimensions: &[AttributeId], callback: CurrentValueCallback) -> Result<Registration, RegistrationError>`、`register_up_down_counter`（同签名）、`stats(&self) -> CurrentValueStats`。

服务槽 `CurrentValueRegistrationService` 包裹 `Arc<dyn CurrentValues>`，三个转发方法与 `Service::NAME = "codeagent.observability.currentvalues"`，写法照 `OperationQueryService`。

调用方按仓规则使用：`ctx.get::<CurrentValueRegistrationService>()` 取得 `ServiceRef`，再 `call(|service, caller| service.register_gauge(caller, ...))`，`caller` 即调用方上下文。

备选“服务方法不接收调用方上下文、由调用方自行包进 effect”被否决：那将无法保证每项登记都是调用方 Fiber 的 effect。备选“按名字字符串登记”被否决：内核层只能引用生成的标识，名字写错要编译失败（`OAD:2386`）。

### D1-5. 登记准入：校验顺序、容量与可重入保护

`CurrentValuesCore::register(caller, metric: &'static MetricDefinition, requested: InstrumentKind, dimensions: &'static [AttributeDefinition], callback)` 按下列顺序执行，任一步失败即返回对应错误且不改变已有登记：

1. 当前线程处于采集回调执行期间（线程局部标志 `COLLECTING` 为真）→ 返回 `Reentrant`。
2. 本代次已取消 → 返回 `Closed`。
3. `caller.fiber()` 为 `None` → 返回 `CallerUnavailable`。
4. `metric.kind` 与 `requested` 不同，或 `metric.kind` 为 `Counter` → 返回 `KindMismatch { metric: metric.name, expected: metric.kind, requested }`。
5. `dimensions` 中任一属性定义的 `name` 不在 `metric.dimensions` 中 → 返回 `UnknownDimension { metric: metric.name, attribute: 该属性名 }`。
6. 该调用方插件（`caller.fiber()?.plugin_identity()`）的有效登记数已达 `limits.per_plugin`，或本代次有效登记数已达 `limits.total` → 返回 `Capacity`。
7. 提供了导出 Meter 且该条目在本代次尚未创建 SDK 仪表 → 按 `metric.kind` 与 `metric.number` 创建仪表并登记回调（见 D1-7）。此步不持有登记表的锁。
8. 在登记表的空闲槽位写入登记，该插件计数加一，有效登记数加一。
9. 把撤销登记挂到调用方的 Fiber 上：用第 3 步取得的调用方 Fiber 句柄调用 `effect_scope()`，得到调用方的 effect 作用域；再调用它的 `defer(EFFECT_LABEL, cleanup)` 登记清理动作，`cleanup` 是一个返回异步结果的闭包，执行时调用该登记的 `revoke()`。`defer` 返回 `Err(GenerationClosed)` 时，撤销第 8 步写入的登记并返回 `CallerClosing`。不使用 `PluginRunContext::effect_named`：登记服务只有调用方的 `Context`，拿不到调用方的 `PluginRunContext`。

成功时返回 `Registration`。第 1 步的线程局部标志只在采集期间为真，是防止在采集线程里创建仪表导致 SDK 自锁的唯一手段；它不是日志抑制用的线程局部状态。

`CurrentValuesLimits { per_plugin: usize, total: usize, points_per_callback: usize }` 的默认值为 `4096`、`65536`、`1024`；核心层提供带 `limits` 参数的 `pub(crate)` 构造函数供测试注入较小上限。

任何 `Err` 都使 `rejected_registrations` 加一；这一步在核心的 `register` 里统一完成，经服务登记与直接调用核心的计数一致。

### D1-6. 登记是调用方 Fiber 的 effect

effect 绑定使用 D1-5 第 9 步的清理闭包；`Registration` 的 `Drop` 与显式 `revoke()` 都调用同一个幂等的 `RegistrationInner::revoke()`：以 `AtomicBool::compare_exchange` 保证只执行一次——从登记表移除槽位、该插件计数减一、有效登记数减一。effect 清理、显式撤销与句柄丢弃三者可按任意顺序、在任意线程发生。

备选“只在 `Registration` 的 `Drop` 里撤销”被否决：调用方若把句柄存进自己的静态量，Fiber 卸载后回调仍会被调用，违反“卸载时撤销”。

### D1-7. 登记表与采集：每代次每条目一个 SDK 回调

SDK 不注销回调（见 Context），因此不能每次登记创建一个仪表。本设计在每个代次内，对每个条目只在第一次登记时创建一个 SDK 仪表，其回调闭包持有核心的 `Arc`；撤销或退役只改登记表，残留的 SDK 回调变成空操作。

登记表 `Table` 由 `RwLock` 保护，内容为：槽位向量 `Vec<Option<Arc<RegistrationInner>>>`（按需 `try_reserve` 扩容，上限 `limits.total`）、空闲槽位栈、按 `PluginIdentity` 的计数、有效登记数。本代次已创建仪表的条目名集合由 `bridge` 的 `Bridge` 持有，仪表创建经它的 `gate` 串行化，不与登记表共用锁。`RegistrationInner { metric, dimensions, callback, owner, slot, revoked: AtomicBool, table: Weak<RwLock<Table>> }`。

一次采集（某个条目的 SDK 回调被调用）依次执行：

1. 本代次已取消 → 直接返回，不读取登记表。
2. 取登记表的读锁，复制该条目全部有效登记的 `Arc`，立即释放读锁。
3. 把线程局部标志 `COLLECTING` 置为真；新建一个空的“本周期已导出属性集”集合。
4. 对每个登记：新建数据点缓冲（D1-9），在 `catch_unwind(AssertUnwindSafe(..))` 内调用回调。
   - 返回 `Ok(Ok(()))`：按提交顺序处理缓冲中的数据点——构造 OTel 属性集，规范化为按键排序的 `key=value;` 串；该串已在“本周期已导出属性集”中 → 丢弃该点并使违规计数加一；否则加入集合并调用 `AsyncInstrument::observe`。
   - 返回 `Ok(Err(_))` 或 panic → 丢弃整个缓冲，失败计数加一。
5. 把 `COLLECTING` 置为假（用作用域守卫保证 panic 时也会复位）。

执行回调期间不持有登记表的锁；提供方在回调里只做内存读取与原子计数。

仪表创建（D1-5 第 7 步）在登记线程上完成，不在采集线程上完成；条目的 `kind` 与 `number` 决定构造方法：`observable_gauge` 按 `u64`/`i64`/`f64` 分别调用 `u64_observable_gauge`/`i64_observable_gauge`/`f64_observable_gauge`，`observable_up_down_counter` 调用 `i64_observable_up_down_counter`；单位取 `metric.unit`；回调闭包为 `move |instrument: &dyn AsyncInstrument<M>| core.collect(metric, &mut |value, attributes| forward(instrument, value, attributes))`。重复点检测使用字符串键而不依赖 `KeyValue` 的哈希实现（`OTel 0.31` 的 `KeyValue` 只派生 `PartialEq`）。

备选“每次登记创建一个 SDK 仪表并在撤销时丢弃句柄”被否决：句柄是零大小类型，丢弃不会注销回调，每次重新挂载都会在 SDK 里永久增加回调。备选“进程级仪表表”被否决：同一进程内的多个 MeterProvider（测试）会相互串扰。

### D1-8. 出错隔离、重复数据点与自观测计数

失败与违规分别累计到核心的原子计数，并在提供了导出 Meter 时经两个同步计数器导出：`obs.subscriber.error`（`u64_counter`，单位 `{error}`）在回调返回错误或 panic 时 `add(1, &[])`；`obs.schema.violation`（单位 `{violation}`）在维度取值归入 `other`、同一周期重复数据点被丢弃时各 `add(1, &[])`。两个计数器的名称与单位取自注册表定义（`MetricId::ObsSubscriberError.definition()` 等），不在代码里写字面量。统计 `stats()` 返回有效登记数与三个计数器的当前值。

### D1-9. 数据点校验与 other 归并

数据点缓冲 `PointBuffer` 实现契约的 `ValueObserver`，创建时 `try_reserve(limits.points_per_callback)`，记录 `metric` 与登记时声明的 `dimensions`。`observe` 依次执行：

1. 登记已撤销 → 返回 `Revoked`。
2. `value` 的数值类型与 `metric.number` 不同 → 返回 `NumberTypeMismatch { expected: metric.number, actual: 提交的类型 }`。
3. `dimensions.len()` 与声明的维度数不同 → 返回 `DimensionCount { expected: 声明数, actual: dimensions.len() }`。
4. 缓冲已满（已有 `points_per_callback` 个点）→ 返回 `TooManyPoints`。
5. 对每个维度值：不在对应属性定义的 `values` 中 → 替换为 `AttributeValue::Text(Cow::Borrowed(OTHER_DIMENSION_VALUE))` 并使违规计数加一；原值保留。
6. 把 `(value, 归并后的维度值)` 追加到缓冲，返回 `Ok(())`。

### D1-10. 组件、服务实现与装配

`CurrentValuesPlugin`（`src\plugin\current_values.rs`）：`Config = Option<Meter>`，`Input = Option<Meter>`，`PrepareError = Infallible`，`ApplyError = ResourceError`，`name()` 返回服务名，`inject` 返回 `InjectSpec::none()`。`apply` 用 `context.cancellation()` 构造 `Arc<CurrentValuesCore>`（提供了 Meter 时创建两个自观测计数器），发布 `CurrentValueRegistrationService`。

服务实现 `ManagedCurrentValues` 持有核心的 `Arc`：`register_*` 把 `MetricId` 解析为定义、把 `&[AttributeId]` 解析为 `&'static [AttributeDefinition]`（经生成的查找函数，初版属性表为空时任何 `AttributeId` 都无法构造），调用核心的 `register`，被拒绝的登记由核心计入 `rejected_registrations`。`stats` 转发核心统计。

bootstrap 侧的改动沿用其现有导出路径；该路径本身偏离两份目标设计，属于待迁移项（见 Migration Plan），本变更不改动它的归属：

- `crates/core/bootstrap/src/observability.rs` 新增 `static EXPORT_METER: OnceLock<Meter>` 与 `pub(crate) fn export_meter() -> Option<Meter>`；新增 `fn publish_export_meter(meter: &Meter)`，在 `providers.metrics.meter("codeagent")` 之后调用它保存该 Meter 的克隆。作用域沿用 `codeagent`，与 bootstrap 现有指标一致。
- `crates/core/bootstrap/src/service/startup.rs` 在 `builtin_runtime::initialize` 之后、`HttpServerService` 之前增加 `runtime.mount_service::<_, CurrentValueRegistrationService>(CurrentValuesPlugin, crate::observability::export_meter())`，使经运行时装配链挂载的插件都能取得服务。

备选“组件自行读取 `opentelemetry::global::meter`”（`fs` 插件的做法）被否决：隐式依赖初始化时序，测试无法隔离，也不符合当前实现的做法“接收端由宿主在装配时可选地传入”（`OSD:31,90`）。这一句是插件主设计对现状的描述，只说明本设计与现状一致，不作为目标设计的依据。

### D1-11. 跨仓工作方式与版本

`observability-service-contracts` 版本 0.2.0 → 0.3.0（纯新增），`CONTRACTS\CHANGELOG.md` 的「待发布」下新增一段说明。Core 根 `Cargo.toml` 在开发期临时加 `[patch."ssh://git@gitcode.com/rit-cac/CodeAgentContracts.git"]` 指向 `../CodeAgentContracts`，提交前移除并 `cargo update`；合入 Core 前先合入契约仓默认分支，否则 `--locked` 检查失败。

### D1-12. 日志与可观测

本变更不新增日志。组件自身的失败与违规经 D1-8 的计数器导出，不建 span。

### D1-13. 测试注入与验证范围

- 契约 crate 的测试全部经公开的生成器与生成物完成，位于 `tests\registry.rs`。
- 核心层（`CurrentValuesCore`）只依赖 `MetricDefinition`，因此内部测试可以在 `tests\unit\current_values\tests.rs` 用 `static` 夹具定义（Gauge `u64`/`i64`/`f64`、UpDownCounter `i64`、带 `transport` 维度的条目）驱动真实代码，并以 `SdkMeterProvider::builder().with_reader(ManualReader::default())` 创建真实 Meter、用 `reader.collect` 手动采集后读取 `ResourceMetrics`。调用方上下文来自在 `Runtime` 上挂载的测试插件的 `apply`。
- 公开接口（`tests\current_values.rs`、`tests\plugin\current_values.rs`）覆盖：服务发布（有/无 Meter）、无 Fiber 的调用方、对计数条目登记被拒、退役后 `Closed`、拒绝计数、初始统计、工厂挂载与退役。
- 覆盖缺口：注册表初版没有 Observable 条目，公开接口上“登记成功—导出—撤销”的用例待首个真实 Observable 条目登记时补充（Open Questions）。

## Risks / Trade-offs

- [OTel SDK 不注销回调，组件每次重新挂载都会在 SDK 的 pipeline 里留下每个已登记条目一个空回调] → 空回调只做一次代次检查即返回；重新挂载极少发生。待 SDK 提供注销能力或 EL-O05 实现时处理。
- [同名条目下两项登记提交相同维度值时后者被丢弃] → 这是 SDK“后者覆盖”语义下唯一不丢数据真相的做法；计入 `obs.schema.violation` 便于发现。
- [注册表初版没有 Observable 条目，核心路径只有内部测试] → 内部测试使用真实 Cordis 生命周期与真实 OTel Meter；缺口记入 Open Questions，由首个 Observable 条目的变更补齐公开用例。
- [bootstrap 持有导出连接，同时偏离可观测架构（导出归 EL-O05）与 bootstrap 设计（只组装，不实现）] → 本变更把它作为过渡安排沿用：组件不自行建立连接，只使用 bootstrap 传入的 Meter，不新增第二个连接或导出路径；迁移列入 Migration Plan 的待迁移项。
- [契约仓与 Core 仓合入顺序] → 开发期用临时 `[patch]`；合入 Core 前先合入契约仓并刷新 `Cargo.lock`。
- [在采集回调内登记会与 SDK 的 pipeline 锁自锁] → 线程局部可重入保护使这类登记立即返回 `Reentrant`。

## Migration Plan

默认装配下 OTLP 未启用时没有行为变化；OTLP 启用时新增两项自观测计数。回退时移除 bootstrap 的挂载与 `EXPORT_METER`，契约 crate 的新增模块可保留。

### 待迁移项（不在本变更范围）

- **把 OTLP 连接与周期导出从 bootstrap 迁到 `observability_service` 的 EL-O05**，使 bootstrap 回到“只组装，不实现”（`BOOT:24`），并落实架构对 EL-O05 的归属（`OAD:4766,4773,4777`）。
  - 触发条件：架构实施计划的 W1（契约注册表初版）与 W4（记录流）完成、W6（OTLP 导出）可以开工时（`OAD:3737-3742`）。本变更交付的注册表指标子集只覆盖 W1 中指标与属性两部分。
  - 迁移范围：`crates/core/bootstrap/src/observability/providers.rs` 的三类导出器与通道、`observability.rs` 中的 Provider 初始化与关停；Context 列出的全部生产方，包括 bootstrap 的六组指标、两个 span、日志目标为 `codeagent_observability` 的记录，以及 `fs` 插件对全局 Meter Provider 的使用；对应的 bootstrap 单元测试与 `apps/server` 集成测试。
  - 对本变更的影响：组件接收 Meter 的方式改为由 EL-O05 提供，`CurrentValuesPlugin` 的接口与登记语义不变。
  - 跟踪情况：bootstrap 设计的差距与迁移表（`BOOT` 第 8 章）目前没有这一项，需要在设计仓补登；补登不属于本变更。

## Open Questions

- 首个真实 Observable 条目（例如 bootstrap 事件连接数迁入 ITF-I16，或内存监控 P2 登记 7 项指标）登记时，需要在 `tests\current_values.rs` 补充经公开接口的“登记成功—导出—撤销”用例；在此之前这些路径只有内部测试。
- 导出作用域名目前由宿主传入的 Meter 决定（bootstrap 用 `codeagent`）；内存监控设计期望作用域名登记在注册表，待 EL-O05/ITF-I10 设计时统一。
- `PendingReplacements` 等宿主替换机制是否能替换本组件未验证；本组件是内置服务，暂不支持替换。

## Test Design

### 测试策略

- 单元测试: 契约 crate 无 `src` 内嵌测试；Core 插件经源模块的 `#[cfg(test)]` 与 `#[path]` 挂接 `tests/unit/current_values/{tests.rs,table/tests.rs,validate/tests.rs,bridge/tests.rs}`，bootstrap 挂接 `tests/unit/service/tests/current_values.rs` 与 `tests/unit/observability/tests/export_meter.rs`。
- 集成测试: 契约 crate 的 `tests/registry.rs`（生成器与生成物）；插件 crate 的 `tests/current_values.rs` 与 `tests/plugin/current_values.rs`（经 `Factory` 挂载真实插件）。
- 依据别名：`R` = `specs/observability-metric-registry/spec.md`，`G` = `specs/current-value-registration/spec.md`，`C` = `specs/current-value-collection/spec.md`，`A` = `specs/current-value-assembly/spec.md`。测试文件别名：`T-REG` = `CONTRACTS\crates\observability-service-contracts\tests\registry.rs`，`T-CORE` = 插件 crate `tests/unit/current_values/tests.rs`，`T-TABLE` = `tests/unit/current_values/table/tests.rs`，`T-VAL` = `tests/unit/current_values/validate/tests.rs`，`T-BRIDGE` = `tests/unit/current_values/bridge/tests.rs`，`T-SDV` = `tests/current_values.rs`，`T-PLUGIN` = `tests/plugin/current_values.rs`，`T-BOOT-SVC` = `crates/core/bootstrap/tests/unit/service/tests/current_values.rs`，`T-BOOT-OBS` = `crates/core/bootstrap/tests/unit/observability/tests/export_meter.rs`。

### Spec → Test 映射

| 行为 | 前置 | Test Function | Type | 期望值 |
|------|------|---------------|------|--------|
| 初版登记两项自观测计数 | 读取初版 `metrics.json` | `sdv_initial_registry_registers_two_self_observation_counters`（T-REG） | sdv | `version` 为 `1.0`；恰有 `obs.subscriber.error`（counter/u64/`{error}`/无维度）与 `obs.schema.violation`（counter/u64/`{violation}`/无维度） `[R:10-13]` |
| 初版没有维度属性 | 读取初版 `attributes.json` | `sdv_initial_registry_registers_no_attribute`（T-REG） | sdv | `version` 为 `1.0`，`attributes` 为空 `[R:14-17]` |
| 生成物与注册表一致 | 初版注册表与其生成物 | `sdv_generated_code_matches_registry`（T-REG） | sdv | 逐字节比较通过 `[R:21-24]` |
| 注册表改动后生成物过期 | 比较函数收到“旧生成物”与“改过 unit 后的期望文本” | `sdv_stale_generated_code_is_reported`（T-REG） | sdv | 返回 `Err`，文本含 `OBSERVABILITY_REGISTRY_WRITE=1` `[R:25-28]` |
| 指标名重复 | 夹具注册表含两个 `obs.dropped` | `sdv_generator_rejects_duplicate_metric_names`（T-REG） | sdv | 报错且信息含 `obs.dropped` `[R:32-35]` |
| 指标名不符合命名规则 | 夹具注册表含 `Obs.Dropped` | `sdv_generator_rejects_metric_name_outside_naming_rule`（T-REG） | sdv | 报错且信息含 `Obs.Dropped` `[R:36-39]` |
| 类型组合不合法 | 夹具条目分别为 counter/i64、counter/f64、observable_up_down_counter/u64、observable_up_down_counter/f64 | `sdv_generator_rejects_invalid_kind_number_combinations`（T-REG） | sdv | 四种组合均报错且信息含条目名 `[R:40-43]` |
| 类型组合合法 | 夹具条目分别为 counter/u64、observable_gauge/u64、observable_gauge/i64、observable_gauge/f64、observable_up_down_counter/i64 | `sdv_generator_accepts_valid_kind_number_combinations`（T-REG） | sdv | 五种组合均生成成功 `[R:44-47]` |
| 维度引用未登记的属性 | 夹具条目 `dimensions` 含 `transport`，属性表为空 | `sdv_generator_rejects_unknown_dimension_attribute`（T-REG） | sdv | 报错且信息含 `transport` `[R:48-51]` |
| 维度引用非维度用途的属性 | 夹具属性 `transport` 的 `usage` 为 `detail` | `sdv_generator_rejects_non_dimension_attribute_in_dimensions`（T-REG） | sdv | 报错且信息含 `transport` `[R:52-55]` |
| 枚举取值不合法 | 夹具属性 `values` 分别为 `[]`、`["a","a"]`、`["a","other"]` | `sdv_generator_rejects_invalid_enum_values`（T-REG） | sdv | 三种情况均报错且信息含属性名 `[R:56-59]` |
| 由标识取得指标定义 | `MetricId::ObsSubscriberError.definition()` | `sdv_metric_id_resolves_subscriber_error_definition`（T-REG） | sdv | `name` 为 `obs.subscriber.error`，`kind` 为 `Counter`，`number` 为 `U64`，`unit` 为 `{error}`，`dimensions` 为空 `[R:63-66]` |
| 由标识取得另一项指标定义 | `MetricId::ObsSchemaViolation.definition()` | `sdv_metric_id_resolves_schema_violation_definition`（T-REG） | sdv | `name` 为 `obs.schema.violation`，`kind` 为 `Counter`，`number` 为 `U64`，`unit` 为 `{violation}`，`dimensions` 为空 `[R:67-70]` |
| 生成物导出版本与保留值 | 读取 `REGISTRY_VERSION` 与 `OTHER_DIMENSION_VALUE` | `sdv_generated_version_and_other_value`（T-REG） | sdv | `1.0` 与 `other` `[R:71-74]` |
| 初版没有属性标识 | 遍历 `AttributeId::ALL` | `sdv_attribute_id_has_no_variant_in_initial_registry`（T-REG） | sdv | 长度为 0 `[R:75-78]` |
| 未提供 Meter 时发布服务 | `Factory.activate(ctx, CurrentValuesPlugin, None)` | `sdv_service_is_published_without_export_meter`（T-SDV） | sdv | `ctx.get::<CurrentValueRegistrationService>()` 返回 `Ok` `[G:10-13]` |
| 提供 Meter 时发布服务 | 同上，配置为 `Some(测试 Meter)` | `sdv_service_is_published_with_export_meter`（T-SDV） | sdv | `get` 返回 `Ok` `[G:14-17]` |
| 对计数条目登记 Gauge | 在挂载的测试插件内，以插件自身上下文为调用方，对 `MetricId::ObsSubscriberError` 调 `register_gauge` | `sdv_counter_entry_cannot_be_registered_as_gauge`（T-SDV） | sdv | `Err(KindMismatch { metric: "obs.subscriber.error", expected: Counter, requested: ObservableGauge })` `[G:21-24]` |
| 对计数条目登记 UpDownCounter | 同上，对 `MetricId::ObsSchemaViolation` 调 `register_up_down_counter` | `sdv_counter_entry_cannot_be_registered_as_up_down_counter`（T-SDV） | sdv | `Err(KindMismatch { metric: "obs.schema.violation", expected: Counter, requested: ObservableUpDownCounter })` `[G:25-28]` |
| 对 Gauge 条目用错方法 | 夹具条目 kind 为 `observable_gauge`（number `i64`），调用 `register_up_down_counter` 语义的核心 `register` | `ut_gauge_entry_rejects_up_down_counter_method`（T-CORE） | ut（内部） | `Err(KindMismatch { expected: ObservableGauge, requested: ObservableUpDownCounter })` `[G:29-32]` |
| 对 UpDownCounter 条目用错方法 | 夹具条目 kind 为 `observable_up_down_counter`，按 Gauge 请求登记 | `ut_up_down_counter_entry_rejects_gauge_method`（T-CORE） | ut（内部） | `Err(KindMismatch { expected: ObservableUpDownCounter, requested: ObservableGauge })` `[G:33-36]` |
| 类型相符的 Gauge 登记 | 夹具 `observable_gauge`/`i64` 条目，调用方为挂载的测试插件 | `ut_gauge_registration_is_accepted`（T-CORE） | ut（内部） | 返回 `Ok`，句柄 `is_active()` 为真，有效登记数为 1 `[G:37-40]` |
| 类型相符的 UpDownCounter 登记 | 夹具 `observable_up_down_counter`/`i64` 条目 | `ut_up_down_counter_registration_is_accepted`（T-CORE） | ut（内部） | 返回 `Ok`，有效登记数为 1 `[G:41-44]` |
| 维度不属于该条目 | 夹具条目 `dimensions` 为空，登记时声明 `name` 为 `runtime` 的属性定义 | `ut_dimension_outside_the_entry_is_rejected`（T-CORE） | ut（内部） | `Err(UnknownDimension { metric: <条目名>, attribute: "runtime" })` `[G:48-51]` |
| 维度属于该条目 | 夹具条目 `dimensions` 含 `transport`，登记时声明 `transport` | `ut_registered_dimension_is_accepted`（T-CORE） | ut（内部） | 返回 `Ok` `[G:52-55]` |
| 调用方没有 Fiber | 以 `Runtime::context()` 为调用方登记 `MetricId::ObsSubscriberError` | `sdv_caller_without_fiber_cannot_register`（T-SDV） | sdv | `Err(CallerUnavailable)` `[G:59-62]` |
| 调用方卸载后登记被撤销 | 测试插件在 `apply` 内登记并把句柄交回测试，随后卸载该插件 | `ut_caller_unload_revokes_registration`（T-CORE） | ut（内部） | 卸载后 `is_active()` 为假；再采集一次，回调调用次数不变 `[G:63-66]` |
| 单个插件达到上限 | `limits.per_plugin = 2`，同一插件已登记 2 项 | `ut_registrations_per_plugin_are_capped`（T-CORE） | ut（内部） | 第 3 项返回 `Err(Capacity)` `[G:70-73]` |
| 撤销后可再次登记 | 同上，撤销其中一项后再登记 | `ut_revocation_frees_capacity_for_a_new_registration`（T-CORE） | ut（内部） | 返回 `Ok` `[G:74-77]` |
| 同一代次达到上限 | `limits.total = 3`，两个插件合计已登记 3 项，任一插件再登记 | `ut_registrations_per_generation_are_capped`（T-CORE） | ut（内部） | 返回 `Err(Capacity)` `[G:78-81]` |
| 默认上限取值 | 读取默认 `CurrentValuesLimits` | `ut_default_limits_match_the_design`（T-CORE） | ut（内部） | `per_plugin == 4096`，`total == 65536`，`points_per_callback == 1024` |
| 显式撤销 | 一项有效登记，显式 `revoke` 后采集一次 | `ut_explicit_revoke_stops_the_callback_and_decrements_live_count`（T-CORE） | ut（内部） | 有效登记数由 1 变 0；该周期无该登记的数据点 `[G:85-88]` |
| 重复撤销 | 两项有效登记，对其中一项撤销两次 | `ut_double_revoke_decrements_live_count_once`（T-TABLE） | ut（内部） | 有效登记数为 1 `[G:89-92]` |
| 退役后登记 | `Factory.activate` 后 `deactivate`，用退役前取得的服务句柄分别调用两个登记方法 | `sdv_retired_component_rejects_registrations`（T-SDV） | sdv | 两次均返回 `Err(Closed)` `[G:96-99]` |
| 退役前的登记失效 | 一项有效登记后取消代次 | `ut_retired_generation_invalidates_registrations`（T-CORE） | ut（内部） | `is_active()` 为假 `[G:100-103]` |
| 在回调内登记 | 回调内用捕获的核心引用与调用方上下文发起登记 | `ut_registration_inside_collection_callback_is_rejected`（T-CORE） | ut（内部） | 回调内得到 `Err(Reentrant)` `[G:107-110]` |
| Gauge 的整数数据点导出 | 夹具 `observable_gauge`/`i64` 条目，回调提交 `I64(7)`，采集一次 | `ut_i64_gauge_point_is_exported`（T-CORE） | ut（内部） | 导出条目名与登记单位一致，Gauge 数据点取值为 7 且不带维度 `[C:10-13]` |
| Gauge 的无符号与浮点数据点导出 | 夹具 `u64` 与 `f64` Gauge 条目，分别提交 `U64(9)`、`F64(1.5)` | `ut_u64_and_f64_gauge_points_are_exported`（T-CORE） | ut（内部） | 两个条目各一个取值为 9 与 1.5 的数据点 `[C:14-17]` |
| UpDownCounter 的数据点导出 | 夹具 `observable_up_down_counter` 条目，提交 `I64(-2)` | `ut_up_down_counter_point_is_exported`（T-CORE） | ut（内部） | 一个取值为 -2 的数据点，单位为登记单位 `[C:18-21]` |
| 每个周期只调用一次 | 一项登记，采集两次 | `ut_callback_runs_once_per_collection`（T-CORE） | ut（内部） | 回调调用计数为 2 `[C:22-25]` |
| 回调未提交数据点 | 回调返回 `Ok` 且不调用 `observe` | `ut_cycle_without_observed_point_exports_nothing`（T-CORE） | ut（内部） | 该条目无数据点；失败计数为 0 `[C:29-32]` |
| 回调返回错误 | 回调先提交 1 个点再返回 `Err` | `ut_callback_error_drops_its_points_and_counts`（T-CORE） | ut（内部） | 该条目无数据点；`obs.subscriber.error` 导出值 1；`callback_failures` 为 1 `[C:36-39]` |
| 回调 panic | 回调在提交前 panic | `ut_callback_panic_drops_its_points_and_counts`（T-CORE） | ut（内部） | 无数据点；`obs.subscriber.error` 导出值 1 `[C:40-43]` |
| 其他登记不受影响 | 同一条目两项登记，第一项 panic，第二项提交 1 个点 | `ut_failing_callback_does_not_affect_other_registrations`（T-CORE） | ut（内部） | 导出 1 个数据点；失败计数 1 `[C:44-47]` |
| 取值不在登记范围内 | `transport` 取值 `["sse","native_websocket"]`，提交 `carrier` | `ut_unlisted_dimension_value_folds_to_other_and_counts`（T-CORE） | ut（内部） | 数据点 `transport="other"`；违规计数 1 `[C:51-54]` |
| 取值在登记范围内 | 提交 `sse` | `ut_registered_dimension_value_is_exported_unchanged`（T-CORE） | ut（内部） | 数据点 `transport="sse"`；违规计数 0 `[C:55-58]` |
| 两项登记提交相同维度值 | 同一条目两项登记都提交 `transport=sse` | `ut_duplicate_point_in_one_cycle_is_rejected_and_counted`（T-CORE） | ut（内部） | 只导出 1 个 `transport="sse"` 的点；违规计数 1 `[C:62-65]` |
| 两项登记提交不同维度值 | 分别提交 `sse` 与 `native_websocket` | `ut_points_with_different_dimensions_are_both_exported`（T-CORE） | ut（内部） | 导出 2 个点；违规计数 0 `[C:66-69]` |
| 数值类型不符 | `i64` Gauge 条目的缓冲收到 `U64(1)` | `ut_number_type_mismatch_is_rejected`（T-VAL） | ut（内部） | `Err(NumberTypeMismatch { expected: I64, actual: U64 })` `[C:73-76]` |
| 维度值少于登记数量 | 声明 1 个维度的缓冲收到 0 个维度值 | `ut_missing_dimension_value_is_rejected`（T-VAL） | ut（内部） | `Err(DimensionCount { expected: 1, actual: 0 })` `[C:77-80]` |
| 维度值多于登记数量 | 声明 1 个维度的缓冲收到 2 个维度值 | `ut_extra_dimension_value_is_rejected`（T-VAL） | ut（内部） | `Err(DimensionCount { expected: 1, actual: 2 })` `[C:81-84]` |
| 数据点数量达到上限 | 默认上限的缓冲连续收到 1025 个点 | `ut_points_beyond_limit_are_rejected`（T-VAL） | ut（内部） | 前 1024 个 `Ok`，第 1025 个 `Err(TooManyPoints)` `[C:85-88]` |
| 未提供导出 Meter 时登记被接纳 | 核心以 `None` Meter 构造，登记一项 | `ut_registration_without_export_meter_is_accepted`（T-CORE） | ut（内部） | 返回 `Ok`；有效登记数 1 `[C:92-95]` |
| 失败与违规各发生一次后的导出 | 提供导出 Meter；一次回调失败、一次维度越界后采集 | `ut_self_observation_counters_are_exported`（T-BRIDGE） | ut（内部） | `obs.subscriber.error` 取值 1、单位 `{error}`；`obs.schema.violation` 取值 1、单位 `{violation}` `[C:99-102]` |
| 初始统计为零 | 插件以 `None` 挂载后读取 `stats()` | `sdv_stats_start_at_zero`（T-SDV） | sdv | 四个字段均为 0 `[C:106-109]` |
| 统计反映登记与拒绝 | 夹具 Gauge 登记一次；再对 `counter` 条目按 Gauge 请求登记 | `ut_stats_reflect_accepted_and_rejected_registrations`（T-CORE） | ut（内部） | `live_registrations == 1`，`rejected_registrations == 1` `[C:110-113]` |
| 拒绝计入统计 | 公开接口上两次类型不符的登记后读取 `stats()` | `sdv_rejections_are_counted_in_stats`（T-SDV） | sdv | `rejected_registrations == 2`，`live_registrations == 0` |
| OTLP 导出未启用 | 测试进程未初始化 OTLP（`export_meter()` 为 `None`），`LocalService::open_configured` 打开 | `ut_local_service_publishes_current_values_without_export_meter`（T-BOOT-SVC） | ut（内部） | `runtime.service::<CurrentValueRegistrationService>()` 为 `Some`；其 `stats().live_registrations` 为 0 `[A:10-13]` |
| OTLP 导出启用 | 以 `config::configure` 与 `Providers::new` 构造 Provider 后调用 `publish_export_meter` | `ut_export_meter_is_published_from_providers`（T-BOOT-OBS） | ut（内部） | `export_meter()` 返回 `Some` `[A:14-17]` |
| 本地服务打开后服务可用 | 同“OTLP 导出未启用”的测试 | `ut_local_service_publishes_current_values_without_export_meter`（T-BOOT-SVC） | ut（内部） | 服务可从运行时取得 `[A:21-24]` |
| 工厂挂载并退役组件 | `Factory.activate(ctx, CurrentValuesPlugin, None)` 后 `deactivate` | `sdv_factory_mounts_and_retires_current_values_component`（T-PLUGIN） | sdv | 挂载后 `get` 为 `Ok`；退役后 `get` 为 `Err` `[A:28-31]` |
| RF1：回调内丢弃自己的登记句柄 | 回调执行中丢弃 `Registration` | `ut_dropping_a_registration_inside_its_own_callback_revokes_it`（T-CORE） | ut（内部） | 登记被撤销、有效登记数减一，采集正常结束，无死锁 |
| RF2：采集进行中另一线程撤销登记 | 采集线程执行回调期间，另一线程调用 `revoke` | `ut_revoke_during_collection_is_safe`（T-CORE） | ut（内部） | 两个线程都正常结束；之后的采集不再调用该回调 |
| RF3：退役后 SDK 残留回调被调用 | 组件退役后对同一 Provider 再采集一次 | `ut_retired_generation_callbacks_are_inert_after_retirement`（T-BRIDGE） | ut（内部） | 不调用任何登记的回调，不导出该条目数据点，不 panic |
| RF4：越过上限后回调继续提交 | 缓冲已满后回调忽略错误并正常返回 | `ut_points_after_the_limit_are_still_exported`（T-VAL） | ut（内部） | 已接受的 1024 个点全部导出 |
| RF5：空字符串维度值 | `transport` 允许 `["sse"]`，提交空串 | `ut_empty_dimension_value_folds_to_other`（T-VAL） | ut（内部） | 归并为 `other`，违规计数 1 |

## Review Focus

1. **回调在采集线程里丢弃自己的登记句柄**：`Registration::drop` 会在采集线程上触发撤销，期望撤销成功、采集继续、不死锁（登记表此时未被采集线程持有）。
2. **采集进行中另一线程撤销或登记**：采集只持有登记快照，期望双方都正常结束，撤销后的登记不再被调用；同一采集线程内的登记返回 `Reentrant`。
3. **退役后 SDK 仍然调用残留回调**：期望只做一次代次检查即返回，不调用消费者回调、不导出、不 panic。
4. **回调越过数据点上限后继续并正常返回**：期望已接受的前 1024 个点照常导出，不被整个丢弃。
5. **空字符串维度值**：不在登记取值范围内，期望归并为 `other` 并计一次违规，而不是被当作缺失维度或原样导出。

其余候选不成立的原因：条目名不合法导致 SDK 返回空仪表的情况被生成器的命名规则挡在注册表之外；OTLP 关闭时没有采集线程，不存在并发场景；`AttributeValue` 目前只有文本一种取值，不存在类型混用输入。
