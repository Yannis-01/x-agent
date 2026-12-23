# Design: observability-perf-monitor-p1

行为权威基线：仓库根 `old_perf.md`（3.x 逆向接口文档）。本文只记录决策与映射，不复述全部字段表。

## 1. 目标与非目标

**目标**

1. 五条 `/api/v2/perf/*` 路由的行为、错误模型、降级语义、资源限制与 `old_perf.md` 一致。
2. 插件保持独立：不接入任何业务路径（见 D7 修订）。timeline 实际只含 sample 事件；hotspots 保持接口形状但无 span 生产者。
3. 采样器为进程级自诊断：RSS + CPU%。默认关闭；`CODEAGENT_PERF_MONITOR` 为真只置 `enabled` 门（埋点照记、status 显示已启用），**不自动启动采样器**——采样器仅经 `POST /perf/enable` 启动，与 3.x 文档化调用链一致（决策 D10）。

**非目标 / 反目标**

- 不做 v1 前缀路由（旧即 404）。
- 不逐字复刻旧 scope 体系（见 §3）。
- 不回读 JSONL 文件服务查询（接口只读内存环形缓冲，同旧）。
- 观测路径失败不得影响业务：埋点、写盘、查询任一失败不改变工具/模型/存储调用结果（对齐仓库观测原则）。

## 2. 总体架构

```text
HTTP /api/v2/perf/*
  → [宿主] access 中间件（Bearer 鉴别，GET=read / POST=write）
  → [插件] perf-monitor src/http.rs（5 个 handler，sdk_route! 契约路由）
      → 共享 Arc<PerfState>：配置覆写 + 采样器句柄 + 环形缓冲 + JSONL 写入器

采样器（tokio interval 任务，enable 生成 / disable 取消）
  → sample 事件（module="process"）→ 环形缓冲 → JSONL 追加

（无业务路径埋点：插件自采样，事件只来自自身的采样器）
```

## 3. 关键决策

### D1. 鉴权映射（方法级）

宿主 `access::check` 按 HTTP 方法分类：GET 走读鉴权，POST/PUT/PATCH/DELETE 需写作用域；Launcher 等价旧 root token 绕过。旧 `perf:read`（3 个 GET）与 `perf:write`（2 个 POST）恰好按方法分割，映射零成本：

| 旧 | 新 |
|---|---|
| root token（绕过 scope） | `RequestPrincipal::Launcher` |
| `perf:read` | GET 的读鉴权（设备令牌 Read 作用域） |
| `perf:write` | POST 的写鉴权（设备令牌 Write 作用域） |
| 401 Bearer 缺失/无效 | 宿主中间件 401（错误信封同构） |
| 403 `auth.scope_insufficient` | 宿主写拒绝响应（401/403 语义等价，`error_code` 措辞不同） |

插件 handler 不做二次 scope 检查（拿不到 token scope），信任宿主中间件。401/403 状态码与错误信封 JSON 结构必须与旧一致（SDK 客户端解析层），验收时用契约测试核对。

### D2. V8 字段填 0，`eventLoopLagMs` 省略

`PerfEventSample` 与 `PerfRecentSample` 的 `heapUsed`/`heapTotal`/`external`/`arrayBuffers` 是必填数值，Rust 进程无 V8 堆语义，固定填 `0.0`。字段必须存在：响应 schema `.strict()`（`deny_unknown_fields`），消费方按字段解析。`eventLoopLagMs` 为 optional 且 3.x 从未采集，直接省略。`cpuPct` 用进程 CPU 时间真实计算（见 D6）。`rss` 真实采集。

### D3. `CODEAGENT_PERF_MAX_FILE_BYTES` 实际生效（有意偏差）

旧系统该变量存在但轮转路径未消费（硬编码 20MB）。新实现读取该变量，默认值 20MiB（`20 * 1024 * 1024`），行为与旧默认一致；仅显式设置该变量时行为优于旧（旧忽略、新生效）。设计为有意偏差并记录，不复刻「配置存在但未消费」的怪癖。

### D4. JSONL 落数据目录

旧默认 `<logDir>/perf/<pid>.jsonl`，旧 server 实测（2026-12-22 调用记录）logDir 为 `<cac>/logs`，即完整默认 `<data_dir>/logs/perf/<pid>.jsonl`（初次按 `<data_dir>/perf` 实现，经实测比对修正）。Core 数据目录已有运行时数据文件先例（sqlite 主库、otel spool）；AGENTS.md「运行证据只写忽略的 tmp/、target/ 或 CI 制品」约束的是开发与测试产物，不适用于本运行时数据文件。`CODEAGENT_PERF_LOG_PATH` 覆写完整路径。`logPath` 为 null（不写文件）时仅内存环形缓冲。

### D5. 契约归属（契约仓，对齐同域先例）

observability 域已有契约全部在契约仓（`observability-service-contracts`、`lightweight-memory-monitor-contracts`）。`PerfRecorderService` 被宿主与插件两侧消费，按同域先例进契约仓新 crate `perf-monitor-contracts`：服务槽（服务名 `codeagent.observability.perf`）+ span/counter/mark 记录类型 + 错误。HTTP DTO 复用 `core-wire::responses::perf` / `requests::perf`，不新增。

### D6. 采样器与 CPU 基准

- `cpuPct` = 两次采样间进程 CPU 时间增量 / 墙钟增量，向下取整，上限 100。进程 CPU 时间跨平台读取：Linux `/proc/self/stat`（utime+stime）、macOS `task_info`、Windows `GetProcessTimes`。RSS 同法（Linux `/proc/self/statm`、macOS `task_info`、Windows `ProcessMemoryCounters`）。参照 `lightweight-memory-monitor` 的 platform reader 模式自写最小实现，不引入新依赖，不跨插件借用其私有模块。
- 首条 `cpuPct = 0`（无基准不算），`disable` 重置基准（否则下次 enable 首个 cpuPct 失真）——两条不变量照搬。
- 采样器为 tokio interval 任务：enable 时立即采样一次再按 `sampleIntervalMs` 周期执行；disable 时取消任务。等价旧 `timer.unref()`：任务持有弱状态 + 取消信号，不阻止进程退出，不阻塞插件退役（退役时随代次取消）。

### D7. 独立性（2026-12-22 修订，用户定位纠偏）

初版按「span 从第一天有数据」在三处业务路径植入计时（工具分发、v2 循环模型阶段、存储观察者），用户明确否决：perf 只是进程监控，须足够独立，理论上只需挂载。修订后：

- 三处业务路径桥全部移除；契约仓 `perf-monitor-contracts` 服务槽随之删除（无消费者）。
- 插件不发布业务消费的服务，插件名 `observability.perf_monitor` 仅用于路由与生命周期。
- timeline 只含 sample 事件（module 固定 `process`）；hotspots 的查询与聚合逻辑保留（接口形状与响应结构兼容旧客户端），但无 span 生产者，结构性为空。
- span/counter/mark 事件类型仍被查询层支持（core-wire DTO 既有形态），未来如需埋点应经独立观察通道而非业务路径植入。

### D10. 启动语义：env 为真不自启采样器

`CODEAGENT_PERF_MONITOR` 为真时：插件激活读取配置置 `enabled=true`——埋点照常记录、status 显示 `enabled=true`；采样器任务**不启动**，sample 事件仅出现在 `POST /perf/enable` 之后（3.x 文档化调用链中 `startPerfSampler` 只被 enable 调用）。`enable` 幂等守卫「已启用且无任务」照常起任务。

### D8. 请求校验

`PerfTimelineQuery`/`PerfHotspotsQuery` 已带 `deny_unknown_fields`（未知 query 字段 → 反序列化失败 → 400）。`limit` 非正整数由 handler 显式校验 → 400（错误信封带校验详情）。`last` 格式无效（不匹配 `^(\d+)([smh])$`）**不过滤返回全部，不报错**（照搬降级语义）。

### D9. 错误信封

统一走 `agent_plugin_http::ApiError`（含 `WWW-Authenticate`）。验收阶段用契约测试核对序列化 JSON 与旧 `{error:{code, error_code?, message, details?}}` 结构一致；不一致处在插件侧补适配，不改通用信封。

## 4. 模块布局与文件清单

**本仓 `crates/core/plugins/observability/perf-monitor/`**（crate `codeagent-plugin-perf-monitor`）：

| 文件 | 职责 |
|---|---|
| `src/plugin.rs` | Cordis 适配入口：inject（可选 `HttpServerService`）、apply（读配置、构建状态、登记路由、发布 `PerfRecorderService`）、代次退役（取消采样器、停清理任务） |
| `src/http.rs` | `HTTP_ROUTES: &[DeclaredRoute]`（5 条 503 回退声明）+ `register()`（`register_contract` + `sdk_route!`）+ 5 个 handler |
| `src/state.rs` | `PerfState`：运行时配置覆写、采样器句柄、启停接口 |
| `src/sampler.rs` | 采样任务、CPU 基准、周期与立即采样 |
| `src/platform/` | `mod.rs` + `linux.rs` + `macos.rs` + `windows.rs`：RSS 与进程 CPU 时间读取 |
| `src/ring.rs` | 环形缓冲（容量默认 1000，`VecDeque` + 满时丢最旧） |
| `src/jsonl.rs` | 逐事件追加、20MiB 轮转（`<pid>_1.jsonl`）、三重清理（7 天 / 200 文件 / 1 小时，12 小时周期，保护活跃文件） |
| `src/timeline.rs` | `parse_window`、窗口过滤、limit 截断（timeline 默认 50 上限 200） |
| `src/hotspots.rs` | span 聚合：module:name 分组，count/totalMs/maxMs，totalMs 降序，limit 默认 20 上限 50 |
| `src/config.rs` | 默认值与校验（interval 正整数、ring 容量、文件上限） |
| `src/env_access.rs` | `declare!` 五个 `CODEAGENT_PERF_*` 变量，`ENVIRONMENT` 读取 |
| `tests/plugin.rs` | 集成：挂载→启用→采样→查询→禁用幂等→退役 |
| `tests/unit/`、`tests/support/` | 单元（ring/window/hotspots/cpuPct/轮转）与夹具 |

**本仓 bootstrap-runtime**：`service/serving.rs` 的 `declared_http_routes()` 增加 perf-monitor `HTTP_ROUTES`；三类 span 接线：工具分发网关链路新增 elapsed 计时（覆盖回退分支的全部业务工具）、模型观测包装层新增完整墙钟 elapsed、存储写事务观察者桥接——三处均取得 `PerfRecorderService` 的 `ServiceRef` 并 `call` 记录 span（服务不可用时跳过，观测失败只计数不传播）。具体挂载点在 tasks 阶段按分发网关与观测包装的现有调用形态细化。

**契约仓 `crates/perf-monitor-contracts/`**：`PerfRecorderService`（`record_span`/`record_counter`/`record_mark`，禁用时零开销丢弃）、记录参数类型、错误类型；Service 槽在 `services` 模块。`Cargo.toml` workspace 成员与 `perf-monitor-contracts` workspace 依赖注册。

## 5. 逐接口行为规范（摘要）

| 接口 | 要点 |
|---|---|
| `GET /perf/status` | `enabled`（env 或运行时覆写）、`sampleIntervalMs`、`logPath`（null=不写文件）、`logSizeBytes`（stat 失败=0）、`bufferedEvents`、`recentSample`（**取缓冲区第一条 sample，即最旧**——照搬旧 quirk） |
| `POST /perf/enable` | 幂等（已启用直接返回）；立即采样一次（首条 cpuPct=0）再起周期任务；响应 `{enabled:true, message:"Perf monitor enabled."}` |
| `POST /perf/disable` | 幂等；取消任务、重置 CPU 基准、**不清缓冲区**；响应 `{enabled:false, message:"Perf monitor disabled."}` |
| `GET /perf/timeline` | `last` 窗口过滤（无效→不过滤）；`slice(-min(limit??50, 200))`；`total`=窗口内总数（截断前） |
| `GET /perf/hotspots` | 仅 span 聚合；module:name 分组；totalMs 降序；`limit??20` 截断 50；`totalSpans`=窗口内 span 数 |

埋点行为：`record_span/counter/mark` 在 `enabled=false` 时直接丢弃（零开销），照搬旧 `recorder.ts:89`。

## 6. 环境变量（全部 `declare!` 登记后经 `ENVIRONMENT` 读取）

| 变量 | 默认 | 说明 |
|---|---|---|
| `CODEAGENT_PERF_MONITOR` | false | 激活时置 `enabled` 门（埋点与 status），不自动启动采样器（见 D10；truthy 判定同旧 `isEnvTruthy`：true/1/yes 等） |
| `CODEAGENT_PERF_SAMPLE_INTERVAL_MS` | 1000 | 采样间隔（毫秒，正数；非法回退默认） |
| `CODEAGENT_PERF_MAX_FILE_BYTES` | 20MiB | 轮转阈值（旧未消费，本实现生效，见 D3） |
| `CODEAGENT_PERF_MAX_RING_EVENTS` | 1000 | 环形缓冲容量 |
| `CODEAGENT_PERF_LOG_PATH` | `<data_dir>/perf/<pid>.jsonl` | 完整路径覆写；空=不写文件 |

## 7. 测试计划

- **单元**（`tests/unit/`）：`parse_window`（合法/非法/单位换算）、limit 截断边界、hotspots 聚合与排序、ring 容量淘汰、cpuPct 基准（首条 0、disable 重置）、JSONL 轮转与三重清理（用 `tests/fixtures` 临时目录）。
- **集成**（`tests/plugin.rs`）：插件挂载后路由可查（经公开 HTTP 接口）、enable→sample→timeline、disable 幂等不清缓冲、退役后 503。
- **HTTP 契约**：五路由 v2 挂载与 v1 404、未知 query 字段 400、`limit=0` 400、`last=abc` 返回 200 全量、错误信封结构与旧格式逐字段核对。
- **门禁**：`python -B scripts/check_plugin_boundaries.py`、`python -B scripts/check_test_layout.py`、`cargo check --workspace --all-targets --locked`、`cargo test --locked -p codeagent-plugin-perf-monitor -p codeagent-plugin-identity-and-credentials`（契约仓测试在契约仓运行）。

## 8. 风险

| 风险 | 缓解 |
|---|---|
| 工具与模型计时为**新增**埋点（分发网关/观测包装层），非纯桥接 | recorder 禁用时零开销（单次 enabled 检查）；计时仅 `Instant::now` 差值；不改原调用逻辑与结果 |
| 采样任务与 Cordis 代次生命周期错配 | 任务句柄归插件代次，退役回调取消；集成测试覆盖退役后 503 |
| ApiError 信封与旧格式字段偏差 | 契约测试逐字段核对（builder 已预核：结构与 `config.invalid_request` 映射成立），插件侧补适配 |
| 契约仓与本仓变更同步 | 契约 crate 先行合入，本仓以 git 依赖默认分支引用；联调可临时 `[patch]` 指向本地检出 |

## 9. 兼容偏差清单（有意为之）

1. `heapUsed`/`heapTotal`/`external`/`arrayBuffers` = 0（Rust 无 V8 堆）。
2. `eventLoopLagMs` 省略（3.x 未采集）。
3. 鉴权方法级映射，403 `error_code` 措辞与旧不同（`TokenScope` 不加 perf 变体）。
4. `CODEAGENT_PERF_MAX_FILE_BYTES` 生效（旧未消费，默认值不变）。
5. span `module`/`name` 为 Core 语义（tools/工具名、model/provider 插件 ID、storage/操作名），聚合键结构兼容；模型 name 非 3.x 的 `llm` 通用名，也与真实模型标识不同。
6. SDK gap client 的无参 `timeline()/hotspots()` 调用走服务端默认值（limit 50/20），行为不变，无需客户端改动。
7. span/counter/mark 事件无生产者（初版的业务路径埋点按独立性要求移除）：timeline 仅 sample 事件，hotspots 恒为空列表。响应形状与字段结构不变。

## 10. 设计者拍板的小项（builder 审查认定可自决，供复核）

- 环形缓冲随插件代次销毁（代次更替即新缓冲）；「disable 不清缓冲」不变量仅指运行期 disable。
- `POST /perf/enable` 继承受宿主写准入与写限流语义（既有中间件行为，不做特殊豁免）。
- JSONL 三重清理任务在首次启用时启动，随代次取消。
- f64 线上数值序列化（如 `134217728.0`）与旧整数（`134217728`）在 JSON 数值语义上等同，客户端解析一致，不做特殊处理。
- 存储 span 的 name 为固定操作名（`write_transaction`/`snapshot`）。
