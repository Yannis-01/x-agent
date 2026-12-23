# perf-monitor P1 实施计划

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** 在 Rust Core 中交付 `perf-monitor` 插件，1:1 复刻旧系统五条 `/api/v2/perf/*` 接口并接入工具/模型/存储三类 span。

**Architecture:** observability 域新 L2 插件持有环形缓冲、采样器与 JSONL；契约仓新增 `perf-monitor-contracts` 服务槽供 tool-runtime（工具 span）与 bootstrap-runtime（模型/存储 span）调用；HTTP 路由经 `register_contract` 挂 v2 前缀。

**Tech Stack:** Rust（axum handler、tokio interval、Cordis 服务槽、core-wire DTO）。

**Spec:** `openspec/changes/observability-perf-monitor-p1/design.md`（决策 D1–D10）+ 行为基线 `old_perf.md`（仓库根）。

## Global Constraints

- 行为基线是 `old_perf.md`；凡本文未覆写的细节以它为准（§9 十二条不变量逐条验收，见 Task 11）。
- 契约仓 = `D:/Sunmao/AgentContracts`（本地检出，git 仓）。本仓经 `[patch]` 联调；**[patch] 不提交**，最终提交前须契约仓 `perf-monitor-contracts` 合入默认分支并移除 [patch] 后 `cargo update`。
- 提交标题 `[Feature] 一句话描述`；正文按 `.gitmessage` 模板，六个字段（含验证截图）各占一行，字段名与冒号用一对字面星号包裹（`*类型：*`），`*Refs / Closes：*` 值留空。
- 提交前门禁：`python -B scripts/check_plugin_boundaries.py`、`python -B scripts/check_test_layout.py`、`cargo check --workspace --all-targets --locked`。
- 测试布局：`tests/unit/`（按源模块相对路径）、`tests/plugin.rs` 集成、`tests/support/`、`tests/fixtures/`；`src/` 内不放测试。
- 环境变量读取只经 `src/env_access.rs` 的 `declare!` + `ENVIRONMENT`，禁止 `std::env::var` 直读（生产库代码）。
- 日志不写值：perf 的 JSONL 是数据文件不是日志；诊断日志只写固定句与计数。
- 插件 crate 结构：`src/plugin.rs` 为 Cordis 入口；workspace `Cargo.toml` 注册 members 与 workspace.dependencies。
- 两仓工作分支：Core `feature/observability-perf-monitor-p1`；契约仓 `feature/perf-monitor-contracts`。

## Review Focus

执行时逐项核对（各自归属任务的测试已列）：

1. `limit=0` / `limit=-1` / `limit=abc` → 400 `config.invalid_request`（Task 8 契约测试）。
2. `last=abc` → 200 全量不过滤，不报错（Task 7 单测）。
3. disable 后 status 的 `recentSample` 仍在、`bufferedEvents` 不清零（Task 8 集成）。
4. 连续两次 enable 幂等：任务只起一个、不重复立即采样（Task 5 单测 + Task 8 集成）。
5. 环形缓冲超容量丢最旧；timeline 的 `total` 是窗口内计数（Task 4、7 单测）。
6. `/api/v1/perf/*` 404；插件未挂载时 `/api/v2/perf/*` 503（Task 8 集成）。
7. JSONL stat 失败时 `logSizeBytes=0`、无 sample 时 `recentSample=null`（Task 8 单测）。
8. `CODEAGENT_PERF_MONITOR=true` 仅置 enabled 门：不调 enable 无 sample 事件、埋点照记（Task 5、10 测试，D10）。

---

### Task 0: 两仓分支与联调 [patch]

**Files:**
- Modify（不提交）: Core 根 `Cargo.toml` `[patch]` 段
- 契约仓: 新分支

**Interfaces:**
- Produces: Core 分支 `feature/observability-perf-monitor-p1`；契约仓分支 `feature/perf-monitor-contracts`；`[patch]` 指向本地契约仓检出（Task 1 完成后才能解析，本任务只建分支）。

- [x] **Step 1: Core 建分支**：`git checkout -b feature/observability-perf-monitor-p1`（保留工作区未跟踪的 `docs/sse-write-filter-guide.md` 不动）。
- [x] **Step 2: 契约仓建分支**：在 `D:/Sunmao/AgentContracts` 执行 `git checkout -b feature/perf-monitor-contracts`。
- [x] **Step 3: 验证**：两仓 `git status` 干净（除上述未跟踪文件）。

### Task 1: 契约仓 perf-monitor-contracts crate

**Files:**
- Create（契约仓）: `crates/perf-monitor-contracts/Cargo.toml`、`crates/perf-monitor-contracts/src/lib.rs`、`crates/perf-monitor-contracts/src/services.rs`、`crates/perf-monitor-contracts/tests/unit/services/tests.rs`
- Modify（契约仓）: 根 `Cargo.toml`（members + `perf-monitor-contracts` workspace 依赖）

**Interfaces:**
- Produces: `perf_monitor_contracts::{DetailValue, SpanRecord, CounterRecord, MarkRecord, PerfRecorderService}`。
  - `PerfRecorderService::NAME = "codeagent.observability.perf"`；实现 `cordis_rs::Service`。
  - 方法：`fn record_span(&self, record: SpanRecord)`、`fn record_counter(&self, record: CounterRecord)`、`fn record_mark(&self, record: MarkRecord)`、`fn enabled(&self) -> bool`（桥接点先查后记）。
  - `SpanRecord { module: String, name: String, duration_ms: f64, ok: bool, size_bytes: Option<f64>, count: Option<f64>, detail: Option<BTreeMap<String, DetailValue>> }`；`CounterRecord { module, name, value: f64 }`；`MarkRecord { module, name, detail: Option<...> }`；`DetailValue` 枚举 `Text(String) | Number(f64) | Flag(bool)`（对齐旧 `PerfSafeValue`）。
- Consumes: 无（首个任务）。

- [x] **Step 1: 写失败测试**：`tests/unit/services/tests.rs` 断言 `PerfRecorderService::NAME == "codeagent.observability.perf"`、`SpanRecord` 字段齐全可构造、`DetailValue` 三变体可序列化（serde JSON 与 `string|number|boolean` 对齐）。
- [x] **Step 2: 跑测试确认失败**：契约仓 `cargo test --locked -p perf-monitor-contracts`，预期编译失败 crate 不存在。
- [x] **Step 3: 实现 crate**：类型 + 服务槽（服务本体在 Core 插件里实现，本 crate 只定义 Service 包装类型与方法转发，形态对齐 `observability-service-contracts` 的 `OperationQueryService`：`PerfRecorderService(Arc<dyn PerfRecorder>)`）。
- [x] **Step 4: 跑测试确认通过**：`cargo test --locked -p perf-monitor-contracts`，PASS。
- [x] **Step 5: Core 加 [patch] 并验证解析**：Core 根 `Cargo.toml` 加 `[patch."ssh://git@gitcode.com/rit-cac/CodeAgentContracts.git"]` 下 `perf-monitor-contracts = { path = "D:/Sunmao/AgentContracts/crates/perf-monitor-contracts" }`（联调段不提交；如用户惯用全量 22 crate patch 则按其现有方式）。`cargo metadata` 无错误。
- [x] **Step 6: 契约仓提交**：`[Feature] 新增 perf-monitor 契约与服务槽`（按模板）。

### Task 2: 插件 crate 骨架

**Files:**
- Create: `crates/core/plugins/observability/perf-monitor/Cargo.toml`、`src/lib.rs`、`src/descriptor.rs`
- Modify: 根 `Cargo.toml`（members + `perf-monitor-contracts` workspace.dependencies 条目）、`crates/core/plugins/observability/perf-monitor/Cargo.toml`

**Interfaces:**
- Produces: crate `codeagent-plugin-perf-monitor`；`PLUGIN_ID = "perf_monitor"`；`DESCRIPTOR`；空 `PerfMonitorPlugin`。
- Consumes: Task 1 的 `perf_monitor_contracts`。

- [x] **Step 1: 建 crate**：Cargo.toml 依赖 `cordis-plugin-sdk`、`perf-monitor-contracts = { workspace = true }`、`agent-plugin-http`、`core-wire`、`core-runtime-services`、`environment-management-contracts`、`core-openapi`；`package.metadata.codeagent` 声明 `observability` 域与职责（对齐 lightweight-memory-monitor 的写法）。
- [x] **Step 2: 写 descriptor/lib**：`#![warn(missing_docs)]`，模块占位（后续任务逐个落地）。
- [x] **Step 3: 验证**：`cargo check --locked -p codeagent-plugin-perf-monitor`，PASS。
- [x] **Step 4: 提交**：`[Feature] perf-monitor 插件骨架与契约接入`。

### Task 3: 配置与环境变量

**Files:**
- Create: `src/config.rs`、`src/env_access.rs`
- Test: `tests/unit/config/tests.rs`、`tests/unit/env_access/tests.rs`

**Interfaces:**
- Produces: `PerfConfig { enabled: bool, sample_interval: Duration, max_file_bytes: u64, max_ring_events: usize, log_path: Option<PathBuf>, data_dir: PathBuf }`；`PerfConfig::from_environment(data_dir) -> Result<Self, ConfigError>`；`is_env_truthy(&str) -> bool`（true/1/yes，忽略大小写）。
- 默认值（照旧）：interval 1000ms、max_file_bytes 20MiB、ring 1000、log_path `None` 表示用默认 `<data_dir>/perf/<pid>.jsonl`（空串环境变量=不写文件）。

- [x] **Step 1: 写失败测试**：truthy 判定表驱动（`"true"/"1"/"yes"/"TRUE"` 为真，`"false"/"0"/""/"abc"` 为假）；interval 非法回退默认；ring 上限钳制；`log_path` 覆写与空值语义。
- [x] **Step 2: 跑测试确认失败**。
- [x] **Step 3: 实现**：`declare!` 登记五个变量（`CODEAGENT_PERF_MONITOR`、`_SAMPLE_INTERVAL_MS`、`_MAX_FILE_BYTES`、`_MAX_RING_EVENTS`、`_LOG_PATH`），经 `ENVIRONMENT.var` 读取；非法数值回退默认（对齐旧 `readPositiveNumberEnv`）。
- [x] **Step 4: 跑测试确认通过**；`python -B scripts/check_plugin_boundaries.py` PASS。
- [x] **Step 5: 提交**：`[Feature] perf 配置读取与环境变量登记`。

### Task 4: 环形缓冲与事件构造

**Files:**
- Create: `src/ring.rs`、`src/events.rs`
- Test: `tests/unit/ring/tests.rs`、`tests/unit/events/tests.rs`

**Interfaces:**
- Produces: `RingBuffer`（`new(capacity)`、`push(&mut self, PerfEvent)` 满丢最旧、`snapshot(&self) -> Vec<PerfEvent>` 浅拷贝时间正序、`len()`）；`events::{build_sample, build_span, build_counter, build_mark}`（返回 `core_wire::responses::perf::PerfEvent` 变体）。
- Consumes: `core_wire::responses::perf`（已存在的 DTO）。
- 事件字段口径：`ts`=毫秒 f64（`Date.now()` 等价）、`pid`=`std::process::id()`、sample 的 `module="process"`、heap 四字段=0（D2）、`eventLoopLagMs` 省略、`cpuPct` 由调用方传入。

- [x] **Step 1: 写失败测试**：容量 3 push 4 条 → snapshot 长度 3 且含最后三条；`build_sample` 字段断言（heap 全 0、module=process、无 eventLoopLagMs 键——序列化后核对）；`build_span` 带 `sizeBytes`/`count`/`detail` 时与不带时的序列化差异。
- [x] **Step 2: 跑测试确认失败**。
- [x] **Step 3: 实现**（`VecDeque` + `Mutex` 由外层持有，ring 本体非同步）。
- [x] **Step 4: 跑测试确认通过**。
- [x] **Step 5: 提交**：`[Feature] perf 环形缓冲与事件构造`。

### Task 5: 采样器与平台读取

**Files:**
- Create: `src/sampler.rs`、`src/platform/mod.rs`、`src/platform/linux.rs`、`src/platform/macos.rs`、`src/platform/windows.rs`
- Test: `tests/unit/sampler/tests.rs`、`tests/unit/platform/tests.rs`

**Interfaces:**
- Produces: `sampler::{cpu_pct, start}`——`start(interval: Duration, emit: Arc<dyn Fn(ProcessSample) + Send + Sync>, stop: watch::Receiver<bool>)`（emit 由装配方接到 ring；任务持 stop 弱等待，不阻塞进程退出）；`cpu_pct(prev: Option<(Duration, Instant)>, now: (Duration, Instant)) -> f64`（无基准=0，`floor`，上限 100；disable 调用方重置 prev）；平台读取 `platform::read_self() -> Option<ProcessSample { rss_bytes: Option<u64>, cpu_time: Option<Duration> }>`。
- Consumes: Task 3 配置、Task 4 events（emit 收到 `ProcessSample` 后由装配方构 sample 事件）。
- D10：`start` 只被 enable 调用；env 只置门（门控在 Task 8 的 `PerfState`）。
- 幂等（重复 start 不起第二个任务）归 Task 8 的 `PerfState::enable`。

- [x] **Step 1: 写失败测试**：`cpu_pct` 无基准=0、正常区间 0–100 向下取整、墙钟为 0 时不 panic；`start` 后 emit 立即收到首条（cpuPct=0）、按周期继续收到、stop 置位后不再收到。
- [x] **Step 2: 跑测试确认失败**。
- [x] **Step 3: 实现**：Linux `/proc/self/statm`+`/proc/self/stat`、macOS `task_info`、Windows `GetProcessTimes`+`ProcessMemoryCounters`（手写，不引新依赖，参照 lightweight-memory-monitor platform 模块）；cfg(target_os) 分派。
- [x] **Step 4: 跑测试确认通过**（Windows 本机跑 windows 分支；其余分支由 CI 矩阵覆盖，测试用 trait 注入模拟数据不依赖真平台）。
- [x] **Step 5: 提交**：`[Feature] perf 采样器与跨平台进程读取`。

### Task 6: JSONL 写入器

**Files:**
- Create: `src/jsonl.rs`
- Test: `tests/unit/jsonl/tests.rs`、`tests/fixtures/`（临时目录由测试自建自清）

**Interfaces:**
- Produces: `JsonlWriter::new(path: PathBuf, max_file_bytes: u64)`；`append(&self, &PerfEvent) -> io::Result<()>`（serde_json 单行 + 换行；超过阈值轮转为 `<pid>_1.jsonl` 并重开主文件）；`size_bytes(&self) -> u64`（stat 失败/不存在=0）；`start_cleanup(&self, shutdown: watch::Receiver<bool>)`（三重清理：>7 天、>200 文件、>1 小时未修改；12 小时周期；保护当前活跃文件；只删 `perf` 目录下 `*.jsonl`）。
- Consumes: Task 4 事件。

- [x] **Step 1: 写失败测试**：追加产生合法 JSONL 行；阈值轮转产生 `<pid>_1.jsonl` 且主文件重置；清理规则表驱动（构造不同 mtime/数量的文件断言保留集）；stat 失败=0。
- [x] **Step 2: 跑测试确认失败**。
- [x] **Step 3: 实现**（`std::fs` 追加 + `Mutex` 串行化写）。
- [x] **Step 4: 跑测试确认通过**。
- [x] **Step 5: 提交**：`[Feature] perf JSONL 持久化轮转与清理`。

### Task 7: timeline/hotspots 查询

**Files:**
- Create: `src/timeline.rs`、`src/hotspots.rs`
- Test: `tests/unit/timeline/tests.rs`、`tests/unit/hotspots/tests.rs`

**Interfaces:**
- Produces: `parse_window(&str) -> Option<u64>`（毫秒；`^(\d+)([smh])$`，s×1000 / m×60_000 / h×3_600_000，不匹配=None）；`query_timeline(events: &[PerfEvent], last: Option<&str>, limit: Option<i64>) -> PerfTimelineResponse`（无效 last=不过滤；`limit` 缺省 50、钳 200；取**最后** N 条；`total`=窗口内总数）；`query_hotspots(events: &[PerfEvent], last: Option<&str>, limit: Option<i64>) -> PerfHotspotsResponse`（仅 span；`module:name` 分组 count/totalMs/maxMs；totalMs 降序；limit 缺省 20、钳 50；`totalSpans`=窗口内 span 数）。
- Consumes: `core_wire::responses::perf::{PerfTimelineResponse, PerfHotspotsResponse, PerfHotspotRow, PerfEvent}`。

- [x] **Step 1: 写失败测试**：`parse_window("10m")=600_000`、`("30s")=30_000`、`("1h")=3_600_000`、`("abc"/"10x"/"")=None`；limit 钳制（50/200、20/50 边界）；取最后 N 条与 total 语义；hotspots 聚合降序与 totalSpans；空 span → `hotspots=[]`。
- [x] **Step 2: 跑测试确认失败**。
- [x] **Step 3: 实现**。
- [x] **Step 4: 跑测试确认通过**。
- [x] **Step 5: 提交**：`[Feature] perf 时间线窗口与热点聚合`。

### Task 8: 状态机、HTTP 边界与插件装配

**Files:**
- Create: `src/state.rs`、`src/http.rs`、`src/plugin.rs`
- Modify: `src/lib.rs`（模块与再导出）
- Test: `tests/plugin.rs`、`tests/unit/state/tests.rs`、`tests/unit/http/tests.rs`

**Interfaces:**
- Produces:
  - `PerfState::new(config: PerfConfig) -> Arc<PerfState>`：`enable()`（幂等；起采样器与清理任务）、`disable()`（幂等；取消任务+重置 CPU 基准；**不清 ring**）、`is_enabled()`、`status() -> PerfStatusResponse`（`recentSample`=ring 中**第一条** sample——照搬旧 quirk）、`timeline_query`/`hotspots_query`、`record_span/counter/mark`（转发 ring+jsonl，禁用时丢弃）。
  - `http::HTTP_ROUTES: &[DeclaredRoute]`（五条，`plugin_id=PLUGIN_ID`，unavailable message `perf monitor is not mounted`）。
  - `http::register(ctx, registrar, state) -> io::Result<()>`：`registrar.register_contract(ctx, sdk_route!(PERF_STATUS), handler)` ×5；handler 用 `Query<PerfTimelineQuery>` 等 + `Option<Extension<RequestPrincipal>>`（principal 校验对齐 command-management 的 `authorize`）+ 400 校验（`limit` 非正整数 → `ApiError` invalid_request）。
  - `plugin.rs`：`inject` 声明 `optional::<HttpServerService>()`；`apply` 读配置→建 state→`provide(PerfRecorderService)`→`http::register`（失败即激活失败）→退役回调（disable+取消任务）；`Plugin::Config = PerfConfig`。
- Consumes: Task 1 服务槽、Task 3–7 全部、`core_openapi::sdk_route!`、`v2::perf::{PERF_STATUS, PERF_ENABLE, PERF_DISABLE, PERF_TIMELINE, PERF_HOTSPOTS}`。
- 响应文案固定：`"Perf monitor enabled."` / `"Perf monitor disabled."`；错误信封走 `ApiError`（builder 预核与旧格式同构）。

- [x] **Step 1: 写失败单测**：state——enable 后 status.enabled=true；连调两次 enable 后 ring 只有 1 条立即采样；disable 后 enabled=false 但 ring 保留；`recentSample` 取第一条 sample；无 sample → null；`logSizeBytes` stat 失败=0；`ApiError::invalid_request` 序列化后 `error.code="invalid_request"`、`error.error_code="config.invalid_request"`、`error.details` 含校验详情（错误信封与旧格式逐字段核对）。
- [x] **Step 2: 跑单测确认失败**。
- [x] **Step 3: 实现 state/http/plugin**。
- [x] **Step 4: 写集成测试** `tests/plugin.rs`：挂载插件（带测试用 HttpServerService 或借 `tests/support` 夹具，对齐 http-server 的 `register_contract.rs` 测试形态）→ GET status 200 结构断言 → POST enable → GET timeline 有 sample → POST disable → timeline 仍有数据；`limit=0` → 400；未知 query 字段 → 400；`last=abc` → 200。
- [x] **Step 5: 跑集成确认通过**：`cargo test --locked -p codeagent-plugin-perf-monitor`。
- [x] **Step 6: 提交**：`[Feature] perf 五接口与插件装配`。

### Task 9: bootstrap 挂载（模型/存储桥已按独立性修订移除）

**Files:**
- Modify: `crates/core/bootstrap-runtime/src/service/runtime_plugins.rs`（挂载 perf-monitor，位置在工具装配之前）、`crates/core/bootstrap-runtime/src/service/serving.rs`（`declared_http_routes()` 加一行）、`crates/core/bootstrap-runtime/src/observability/component.rs`（模型 elapsed）、`crates/core/bootstrap-runtime/src/observability/storage_metrics.rs` 或其观察者接线处（存储桥）、`crates/core/bootstrap-runtime/Cargo.toml`（依赖）
- Test: `crates/core/bootstrap-runtime/tests/unit/service/observability_perf/tests.rs`（新增）

**Interfaces:**
- Consumes: Task 1 服务槽、Task 8 插件（`PerfMonitorPlugin`、`PerfConfig`）。
- Produces: 挂载点 `mount_service::<_, PerfRecorderService>(PerfMonitorPlugin, PerfConfig::from_environment(data_dir)?)`；模型桥：`observe(Component::Model, …)` 处取 `Instant::now` 差值 + `TextProviderIdentity.plugin_id` 作 name，`module="model"`；存储桥：现成观察者回调里补 `record_span(module="storage", name=<write_transaction|snapshot>, elapsed, ok)`。桥均经 `ServiceRef<PerfRecorderService>`（宿主 `runtime.context().get`），服务缺失时跳过。

- [x] **Step 1: 写失败测试**：注入 fake `PerfRecorderService`（记录调用）→ 走一次模型观测包装与一次存储写观察 → 断言收到 `record_span`（module/name/ok、duration>0）；recorder 缺失时不 panic。
- [x] **Step 2: 跑测试确认失败**。
- [x] **Step 3: 实现挂载与两处桥**（不改原计时与调用逻辑，观测失败静默计数）。
- [x] **Step 4: 跑测试确认通过**；`cargo check --workspace --all-targets --locked`。
- [x] **Step 5: 提交**：`[Feature] 宿主挂载 perf 插件并桥接模型与存储 span`。

### Task 10: （已移除）tool-runtime 工具 span 桥

**Files:**
- Modify: `crates/core/plugins/tools-and-extensions/tool-runtime/src/runtime/checked.rs`（或分发路径中工具名与结果都在作用域的层，实现时按 `data.call().name` 所在链路定位）、`crates/core/plugins/tools-and-extensions/tool-runtime/Cargo.toml`
- Test: `crates/core/plugins/tools-and-extensions/tool-runtime/tests/unit/runtime/perf_bridge/tests.rs`

**Interfaces:**
- Consumes: Task 1 `PerfRecorderService`（惰性解析：`OnceLock<Option<ServiceRef<PerfRecorderService>>>`，先例 command-management `set_hook_lookup`）。
- Produces: 工具调用完成处 `record_span(module="tools", name=<工具名>, duration_ms, ok, size_bytes=None, count=None)`；插件 apply 时初始化惰性查找闭包。

- [x] **Step 1: 写失败测试**：注入 fake recorder → 执行一次工具调用 → 断言 `record_span` 收到工具名与耗时；禁用时 fake 不收到任何事件。
- [x] **Step 2: 跑测试确认失败**。
- [x] **Step 3: 实现桥**（`Instant::now` 差值；`ctx.get::<PerfRecorderService>` 失败→OnceLock 存 None 永不再试或按代次重试，取实现简单者并测试覆盖）。
- [x] **Step 4: 跑测试确认通过**；`python -B scripts/check_plugin_boundaries.py`。
- [x] **Step 5: 提交**：`[Feature] 工具调用桥接 perf span`。

### Task 11: 兼容验收与收尾门禁

**Files:**
- Create: `tests/compat.rs`（插件 crate 集成）
- Modify: `openspec/changes/observability-perf-monitor-p1/tasks.md`（勾选完成项）

**Interfaces:**
- Consumes: 全部前序任务。

- [x] **Step 1: 写验收测试**（对照 old_perf.md §9 十二条不变量逐条断言）：幂等×2、disable 不清缓冲、CPU 基准重置、limit 截断、hotspots 仅 span 降序、module=process、JSONL 异常不影响主流程（写失败注入）、禁用埋点丢弃、enable 响应字面量、v1 404、未挂载 503。
- [x] **Step 2: 全量回归**：`cargo test --locked --workspace`；门禁三条命令全绿。
- [x] **Step 3: 移除 [patch] 前提核对**：确认契约仓分支已推送/合入（与用户确认时机）；移除 [patch]、`cargo update -p perf-monitor-contracts`、`cargo check --locked` 通过。
- [x] **Step 4: 提交**：`[Feature] perf 监控兼容验收与收尾`。
- [x] **Step 5: 收尾清理审查**：删除联调期间产生的临时脚本/输出（`tmp/` 之外的），报告保留项及原因。

## 执行说明

- 契约仓提交先于 Core 最终提交；Core 的 git 依赖在契约 crate 合入默认分支前无法脱离 [patch] 解析（Task 11 Step 3 与用户确认）。
- Task 5/9/10 涉及平台差异与宿主接线，实现时若发现接线点与计划锚点不符（如工具名实际不在 `checked.rs` 链路），以「工具名 + 结果 + 耗时三者都在作用域的最早公共层」为原则重新定位并在提交信息说明。


## 修订：独立性收缩（2026-12-22，用户定位纠偏）

用户明确定位：perf 是独立进程监控，只需挂载。三处业务路径 span 桥（v2 循环模型阶段、tool-runtime 分发、存储观察者）与契约仓 `perf-monitor-contracts` 全部移除；插件回归纯挂载形态。回归：perf-monitor 58 例、agent-runtime、tool-runtime 全过；门禁两条绿。
