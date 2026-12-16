## Context

`core-openapi` 与 `core-wire` 已定义 `server.reload`（`ReloadRequest` / `ReloadResult`）与 `instance.dispose`（`InstanceDisposeQuery` / `BooleanResponse`）的 v1/v2 契约，但 Core Bootstrap 没有注册路由；`apps/server/tests/integration/rust_sdk.rs` 用夹具路由让 `instance.dispose` 固定返回 `true`。工作区已有一版基于 Cordis 事件转发的实现（未提交），本 change 以本设计为对照对其进行对齐、补齐测试并提交。

### 横切约定

策略: 翻译→重构
参考源: `docs/server-reload-and-instance-dispose.md` §4.3（258-284 行）、§4.5（305-325 行）、§4.6（327-338 行）、§5.3（414-434 行）、§5.5（446-459 行）、§5.6（460-472 行）、§6（519-557 行）；旧 CodeAgent `D:\workspace\CodeAgent\packages\codeagent\src\server\httpapi-cac\routes\handlers\reload-cac.ts::handleReloadRoute`、`...\routes\handlers\instance-cac.ts::handleInstanceDisposeRoute`、`...\services-cac\instanceDisposeRuntime-cac.ts::createInstanceDisposeRuntime`

- 事件契约在本 change 中新增、没有旧符号可对照，按 `specs/server-lifecycle-events/spec.md` 自主设计；HTTP 转发行为以上述旧 handler 为权威源翻译。
- 用户裁决：HTTP 层只派发事件并收集结果，不实现 `ReloadParticipant` 注册表/端口，不新增任何业务 crate 的订阅者。
- Bootstrap 只使用 `cordis-rs`；插件只使用 `cordis-plugin-sdk`。事件契约放在 `core-runtime-services`（生命周期类能力），不依赖 `core-wire`；wire 枚举与领域枚举只在 HTTP 边界转换。
- 请求/响应类型沿用 `core_wire` 既有定义，不改 OpenAPI；`sessionId` 查询参数、workspace 到 cwd 的解析、关闭会话均不在本 change 范围。
- reload 聚合完成后，只要不是全部失败（200 / 207）就向全局流发布 `server.reloaded`（新增能力），载荷为 `scope`、去重后的 `types`、与响应一致的 `results` 以及请求携带的 `directory` / `workspace`；全部失败（500）时不发布。`server.reloaded` 与 `server.instance.disposed` 在 SSE 公开事件目录登记为进程级事件。
- 未认证请求由 `crates/core/bootstrap/src/service/access.rs` 的全局访问中间件统一以 `401` + `permission_denied` 标准错误体（`type` 为 problem-details URI `https://codeagent/errors/permission_denied`）拒绝；本 change 不修改该中间件，也不复刻旧 TS handler 的 `unauthorized` 响应体。
- 事件派发固定使用 `EventRouting::Broadcast` 与 `DispatchMode::Parallel`；`reload` 每个请求类型派发一次并 `collect().await`，类型之间按固定顺序串行。
- Cordis `Dispatch::collect()` 在任一回调返回 `Err` 时丢弃全部成功行；转发层把 `DispatchError::Callbacks` 映射为失败数，并要求订阅者把业务失败写进结果输出而不是回调错误。
- handler 自产的所有错误响应（400 / 409 / 503）统一使用 Core `ErrorResponse` problem-details 形状（`crate::models::ErrorResponse::new(code, detail, retryable).with_status(status)`），与 `turns.rs` 等既有 handler 一致；`code` 是调用方可依赖的稳定错误码。
- `server.instance.disposed` 是进程级事件：SSE 总线（基于 Scope 与独立事件日志）只把它发布到全局流；实例流按 workspace 绑定，不接收该事件，也不会因此关闭。本 change 不修改 `sdk-integration` 的 SSE 实现。
- 测试放在 `crates/core/bootstrap/tests/`，不在 `src/` 内写测试；日志只记录计数与固定文案，不记录路径、查询参数或响应体。

### 知识路由

tags: []
routed_skills: []

`rb-knowledge-routing` 技能与 bot-brain 在当前会话不可用；`rustbot-pack render --point design:pre` 的 prompts / skills / tools / gates 均为空。

## Goals / Non-Goals

**Goals:**

- 为 v1/v2 `POST /server/reload` 与 `POST /instance/dispose` 提供生产路由，保持旧版状态码、响应体与 `server.instance.disposed` 行为。
- HTTP 层与业务 crate 通过两个 Cordis 事件解耦；订阅者只需实现事件契约即可参与重载或处置。
- 未接入的类型在重载结果中如实记为失败，不静默成功。

**Non-Goals:**

- skills / commands / agents / mcp / plugins / extensions 的实际重载逻辑，以及会话中止、等待项清理等 dispose 业务逻辑。
- `ReloadParticipant` / `ReloadRegistryService` / `ReloadCoordinatorService` 端口方案。
- 按 `sessionId` 处置、workspace 身份解析、关闭会话。

## Decisions

### 文件结构

| 文件 | 职责 | 依据 | 归属任务 |
|---|---|---|---|
| `crates/core/contracts/core-runtime-services/src/server_lifecycle.rs` | 定义 `ReloadRequested`、`InstanceDisposeRequested` 事件与参与者结果类型 | `specs/server-lifecycle-events/spec.md`；`docs/server-reload-and-instance-dispose.md:523-546` | 1 |
| `crates/core/contracts/core-runtime-services/src/lib.rs` | 导出 `server_lifecycle` 模块 | `crates/core/contracts/core-runtime-services/src/lib.rs:12-14` | 1 |
| `crates/core/bootstrap/src/server_lifecycle.rs` | 两个接口的鉴权、归一化、事件派发、结果聚合、状态码与 SSE 发布 | `reload-cac.ts::handleReloadRoute`（30-94 行）；`instance-cac.ts::handleInstanceDisposeRoute`（10-15 行）；`instanceDisposeRuntime-cac.ts::createInstanceDisposeRuntime`（36-55 行）；`docs/server-reload-and-instance-dispose.md:258-284`、`:414-434`、`:460-472` | 1 |
| `crates/core/bootstrap/src/lib.rs` | 注册 v1/v2 路由 | `docs/server-reload-and-instance-dispose.md:305-325`、`:446-459` | 1 |
| `crates/core/bootstrap/src/models.rs` | `ServerState` 持有生命周期事件上下文与实例级重载锁 | `docs/server-reload-and-instance-dispose.md:262-264` | 1 |
| `crates/core/bootstrap/src/service/startup.rs` | 启动时把运行时上下文绑定到 `ServerState` | `docs/server-reload-and-instance-dispose.md:305-311` | 1 |
| `crates/core/bootstrap/tests/integration/server_lifecycle.rs` | 通过公开 HTTP/SSE 接口验证事件转发 | `specs/server-reload-forwarding/spec.md`；`specs/instance-dispose-forwarding/spec.md`；`docs/server-reload-and-instance-dispose.md:576-610` | 1 |
| `apps/server/tests/integration/rust_sdk.rs` | 删除固定返回 `true` 的 dispose 夹具路由 | `docs/server-reload-and-instance-dispose.md:621` | 1 |
| `crates/core/plugins/session-controller/src/instance_dispose.rs` | 订阅 dispose 事件，列出目标会话并中止活动 Run（兼容模式，不关闭会话） | `instanceDisposeRuntime-cac.ts::createInstanceDisposeRuntime`（36-45 行） | 1 |
| `crates/core/bootstrap/src/service/public_events.rs` | 把 `server.reloaded` 与 `server.instance.disposed` 登记为进程级公开事件 | `specs/server-reload-forwarding/spec.md`；`specs/instance-dispose-forwarding/spec.md` | 1 |
| `docs/server-reload-and-instance-dispose.md` | 用户指定的参考设计，随 change 入库 | 用户指定参考文档 | 1 |

### D1-1. 事件契约归属与形状

事件契约放在 `core-runtime-services::server_lifecycle`，不依赖 `core-wire`。`ReloadRequested` 携带 `reload_id`、`scope`、`target`、`directory`、`workspace`，一次派发只针对一个 `target`，输出 `ReloadPartResult { success, failed, errors }`；`InstanceDisposeRequested` 携带 `directory`、`workspace`、`session_id`，输出 `InstanceDisposePartResult { aborted_sessions, closed_sessions, errors }`。两个事件的 `Output` 都是参与者结果，订阅者用 `Listener::<Event>::responder` 返回 `Ok(None)` 表示不处理。`session_id` 本 change 固定为 `None`，为未来按会话处置保留扩展位而不改事件签名。

备选：按类型拆成六个事件（`server.reload.requested.skills` 等）。不采用：事件数量随类型增长，排序仍由调用方保证，而单一事件加 `target` 字段已能让订阅者只处理自己的类型。

### D1-2. 转发层位置与状态持有

HTTP 转发实现为 `crates/core/bootstrap/src/server_lifecycle.rs`，在 `router_with_transport` 注册四条路由。`ServerState` 新增 `lifecycle_context: Option<cordis_rs::Context>` 与 `reload_lock: Arc<tokio::sync::Mutex<()>>`；`service/startup.rs` 在创建 `ServerState` 后调用 `bind_lifecycle_context(runtime.context())`。锁按 `ServerState` 实例持有而不是进程级静态，避免同一进程内多个服务实例互相拒绝。

备选：把转发层做成插件并通过 `HttpRegistrar` 注册路由。不采用：这两个接口是宿主生命周期接口，Bootstrap 已持有 `ServerState`、鉴权与 SSE 总线绑定；设计文档 §4.5 同样选择 Bootstrap 承载。

### D1-3. reload 的归一化、派发与聚合

1. 未认证请求由全局访问中间件返回 `401` 与 `permission_denied` 标准错误体；handler 开头的 `allows_write` 检查保留为纵深防御。
2. `scope` 缺省 `all`；`types` 缺省全部六类，空数组返回 `400 invalid_request`；去重后按 `skills, commands, agents, extensions, mcp, plugins` 排序。查询参数 `directory` / `workspace` 去空白，空白视为 `None`。`ServerState` 未绑定生命周期上下文时返回 `503 unavailable`（正常启动路径总会绑定）。
3. `tokio::sync::Mutex::try_lock` 失败返回 `409 active_prompt_conflict`；guard 随请求 future 释放。
4. 对每个类型构造 `ReloadRequested`（同一 `reload_id`，`reload_id` 由时间戳加进程内序号生成），用 `Broadcast` 路由、`DispatchMode::Parallel` 派发并 `collect().await`。同一类型的订阅者并行执行，类型之间串行。
5. 聚合：有输出时 `success` / `failed` 饱和相加、`errors` 追加；无输出时记 `failed = 1` 与 `reload participant unavailable: <type>`；`collect` 返回 `Callbacks` 失败时该类型整体记为失败：`success = 0`、`failed = max(1, 失败回调数)`，`errors` 记 `reload participant callback failed: <信息>`；其他派发错误同样记为失败。
6. 响应体 `{"results": {<type>: {success, failed, errors}}}`；总失败为 0 返回 `200`，存在成功返回 `207`，否则 `500`。
7. 状态不是 `500` 时向 SSE 总线追加进程级事件 `server.reloaded`，载荷 `{scope, types, results, directory?, workspace?}`；总线未装配时跳过发布。

备选：无订阅者时省略该类型或记为成功。不采用：旧实现每个类型都有执行者，省略会让客户端误以为已重载；设计文档 §4.3 第 6 步要求插入失败结果。

裁决（审计 F2）：Cordis `collect()` 不提供逐监听器收集，无法在回调错误时保留同类型其他响应者的成功行；接受“回调错误使该类型整体失败”，`success` 记 0。业务失败必须写进 `ReloadPartResult`，回调 `Err` 只代表订阅者程序缺陷。

### D1-4. 非法枚举值的处理

请求体通过 `axum::Json<ReloadRequest>` 解析，`scope` 或 `types` 含契约外字符串、`types` 为 `null` 或非数组、`scope` 为 `null` 时由 serde 拒绝，axum 返回 `422 Unprocessable Entity`，而不是旧 handler 手工校验的 `400`。接受该差异：这类请求本身违反 OpenAPI 枚举与类型，SDK 不会生成；空数组仍按旧语义返回 `400`。

### D1-5. dispose 的目标解析、收集与事件发布

1. 未认证请求由全局访问中间件返回 `401` 与 `permission_denied` 标准错误体；handler 开头的 `allows_write` 检查保留为纵深防御。
2. `directory` 去空白，缺省回退到 `std::env::current_dir()`；`workspace` 去空白；两者原样透传，不解析 workspace、不规范化路径。`ServerState` 未绑定生命周期上下文时跳过派发，直接走第 6 步返回 `200 true`（与旧 handler 没有 runtime 时的宽松行为一致）。
3. 派发一次 `InstanceDisposeRequested`，`Broadcast` + `Parallel` + `collect().await`；成功输出累加 `aborted_sessions` / `closed_sessions` 并收集 `errors`，回调失败转为 `dispose participant callback failed: <信息>`。
4. 收集完成后向 SSE 总线追加无会话事件 `server.instance.disposed`，载荷 `{directory, workspace?, reason: "instance.dispose"}`；总线未装配时跳过发布。
5. 存在参与者错误时记录一条 `warn`，属性只含 `aborted_sessions`、`closed_sessions`、`error_count`。
6. 无论是否有订阅者、订阅者是否出错，都返回 `200` 与 `true`。

备选：参与者出错时返回 `500`。不采用：旧 handler 在没有 runtime 时也返回 `true`，客户端把非 `true` 视为处置失败；错误通过日志暴露。

### D1-6. 测试夹具

删除 `apps/server/tests/integration/rust_sdk.rs` 中 `FixturePlugin` 注册的 `/api/v1|v2/instance/dispose` 固定路由，避免与生产路由重叠；SDK 测试继续断言 `instance_dispose` 返回 `true`，但走生产路由。

### D1-7. 鉴权响应体沿用 Core 中间件

旧 TS handler 自己返回 `401 {"error":"unauthorized"}`。Core 的全局访问中间件在 handler 之前就以 `401` + `code = permission_denied` 拒绝未认证请求，所有既有路由都是这一行为。本 change 保留中间件行为，只让 handler 的 `allows_write` 检查作为纵深防御。

备选：修改 `service/access.rs`，让这四条路由绕过中间件、由 handler 返回旧响应体。不采用：为复刻错误码字符串改动共享安全中间件，且会让这四条路由成为全仓唯一返回不同未认证错误体的接口。

### D1-8. disposed 事件只进入全局流

SSE 总线上游已重构为“按业务 Scope 绑定 workspace、独立事件日志回放”：实例流按 workspace 读取日志，进程级事件通过 `SseEventBusService::append` 以 `workspace = None` 写入，只有全局视图可见。`server.instance.disposed` 因此只送达全局流；实例流不接收它，也不会像旧实现那样在事件后关闭。客户端在全局流上感知实例处置并清理本地状态。

备选：修改 `sdk-integration`，让实例流接收并因该事件关闭。不采用：与上游“缺目录的业务事件不得借进程事件豁免传播”的 Scope 隔离规则冲突，且实例流不再持有目录过滤语义。

### D1-10. 会话侧订阅者恢复旧版中止能力

用户决定先维持旧能力：`session-controller` 的 `instance_dispose` 模块订阅 `server.instance.dispose.requested`，按 `workspace`（优先）或 `directory` 列出目标会话，对每个会话调用 `AgentRuntimeApi::abort`；`Accepted` / `AlreadyInterrupting` 计入 `aborted_sessions`，`NotRunning` / `StaleRun` 视为已停止。不调用 `AgentRuntimeApi::dispose`，不关闭会话，`closed_sessions` 保持 0；真正的实例销毁留待后续决定。

## Risks / Trade-offs

- [业务 crate 尚未订阅事件] → 默认 `types` 的重载至少返回 `207`，只请求未接入类型时返回 `500`；这是如实结果，业务 crate 按事件契约订阅后自然恢复 `200`。
- [`collect()` 在部分回调失败时丢弃成功行] → 已裁决为“回调错误使该类型整体失败”（D1-3），状态码为 `500`；契约要求订阅者把业务失败写进输出，回调错误只留给程序缺陷。
- [非法枚举值返回 `422` 而非旧版 `400`] → 仅影响手写非法请求，SDK 不受影响；记录在 D1-4。
- [重载互斥只在进程内生效] → 单机宿主一个数据目录一个服务实例，跨进程互斥不在范围。
- [`server.reloaded` 是新增能力] → 旧 CodeAgent 的 handler 不发布该事件；只进入全局流，客户端需订阅全局流；全部失败时不发布，避免误报已重载。
- [全仓 Wave 门控的 build / test 资源开销大] → 使用仓库 `bot-gate.toml` 的 `jobs = 2` 预算，必要时降低并行度，不放宽门禁。

## Test Design

### 测试策略

- 单元测试: 无。`src/` 内禁止测试；转发逻辑全部通过公开 HTTP 与 SSE 接口验证。
- 集成测试: `crates/core/bootstrap/tests/integration/server_lifecycle.rs` 以 `LocalService::open` 启动服务，挂载一个订阅两个事件的测试插件，用原始 TCP 客户端发送 HTTP 请求与读取 SSE 帧；`apps/server/tests/integration/rust_sdk.rs` 验证 SDK v1/v2 通过生产路由调用 `instance_dispose`。

### Spec → Test 映射

| 行为 | 前置 | Test Function | Type | 期望值 |
|------|------|---------------|------|--------|
| 每个请求类型一次派发、`reload_id` 相同、请求顺序不改执行顺序、重复类型去重 | 测试插件记录 `reload_id` 与 `target`；请求 `types = ["mcp", "skills", "skills", "extensions"]` | `fn reload_dispatches_each_type_and_collects_results()` | sdv | 调用序列为 `skills, extensions, mcp`，三次 `reload_id` 相同 `[docs/server-reload-and-instance-dispose.md:258-270]` |
| 响应者返回 `None` 视为无参与者 | 同上，插件对 `extensions` 返回 `None` | `fn reload_dispatches_each_type_and_collects_results()` | sdv | `results.extensions.failed = 1`，状态 `207` `[docs/server-reload-and-instance-dispose.md:272-280]` |
| 未认证请求被拒绝 | 无 `Authorization` | `fn reload_requires_write_authorization()` | sdv | `401`，`type = https://codeagent/errors/permission_denied`，`code = permission_denied`，`detail = Bearer token required`，插件未收到调用 `[crates/core/bootstrap/src/service/access.rs:686-700]` |
| 缺省类型与固定顺序 | 请求体 `{}`；插件对所有类型返回成功 | `fn reload_defaults_to_all_types_in_canonical_order()` | sdv | 调用序列 `skills, commands, agents, extensions, mcp, plugins`；`results` 含六个键；状态 `200` `[docs/server-reload-and-instance-dispose.md:268-272]` |
| 空 `types` 被拒绝 | 请求体 `{"types": []}` | `fn reload_rejects_empty_types()` | sdv | `400`，Core `ErrorResponse` 的 `code = invalid_request`，插件未收到调用 `[reload-cac.ts:50-53]` |
| `types` 为 `null` | 请求体 `{"types": null}` | `fn reload_rejects_null_types_with_422()` | sdv | `422`，插件未收到调用 `[crates/core/bootstrap/src/server_lifecycle.rs::D1-4]` |
| 非法枚举值 | 请求体 `{"scope": "team"}` | `fn reload_rejects_invalid_enum_values()` | sdv | `422`，插件未收到调用 `[docs/server-reload-and-instance-dispose.md:327-337]` |
| `scope` / `directory` / `workspace` 透传 | 查询参数带空白包裹的目录、`workspace = ws-1`，目录可以不存在；请求体 `scope = project, types = ["skills"]` | `fn reload_passes_scope_directory_and_workspace()` | sdv | 插件收到 `scope = Project`、`directory = Some("D:/workspace/missing")`、`workspace = Some("ws-1")` `[docs/server-reload-and-instance-dispose.md:327-337]` |
| 同类型多个响应者结果相加 | 两个插件都处理 `skills`，分别返回 `success = 1` 与 `success = 2, errors = ["late"]` | `fn reload_sums_multiple_participants_per_type()` | sdv | `results.skills = {success: 3, failed: 0, errors: ["late"]}`，状态 `200` `[docs/server-reload-and-instance-dispose.md:272-280]` |
| 回调错误使类型整体失败 | `commands` 有两个响应者：一个返回 `success = 1`，另一个返回回调错误 `boom` | `fn reload_reports_a_failed_participant_callback()` | sdv | 状态 `500`，`results.commands = {success: 0, failed: 1}`，`errors` 含 `reload participant callback failed: boom` `[docs/server-reload-and-instance-dispose.md:272-280]` |
| 锁在失败后释放 | 上一步返回 `500` 后再请求 `types = ["skills"]` | `fn reload_reports_a_failed_participant_callback()` | sdv | 第二次请求状态 `200` `[docs/server-reload-and-instance-dispose.md:262-264]` |
| 全部失败映射 `500` | 请求 `types = ["mcp"]`，插件返回失败 | `fn reload_maps_all_failures_to_500()` | sdv | `500`，`results.mcp.failed = 1` `[reload-cac.ts:84-92]` |
| v1 与 v2 共用事件名 | 分别请求 v1 与 v2 的 `skills` 重载 | `fn reload_v1_route_forwards_like_v2()` | sdv | 两次都 `200`，插件收到的事件类型名均为 `server.reload.requested` `[docs/server-reload-and-instance-dispose.md:305-311]` |
| 并发重载冲突 | 插件对 `skills` 阻塞直到通知；第一个请求进行中时发第二个请求 | `fn reload_conflicts_while_another_reload_is_in_progress()` | sdv | 第二个请求 `409`，Core `ErrorResponse` 的 `code = active_prompt_conflict`；放行后第一个请求 `200` `[reload-cac.ts:73-77]` |
| 非全部失败时发布 `server.reloaded` | 订阅全局流；请求 `types = ["skills", "mcp"]`，`skills` 成功、`mcp` 失败 | `fn reload_publishes_reloaded_event_after_partial_success()` | sdv | 状态 `207`；全局流收到 `server.reloaded`，`properties.scope = project`、`types = ["skills", "mcp"]`、`results.skills.success = 1`、`results.mcp.failed = 1`、带 `directory` 与 `workspace` `[D1-3 第 7 步]` |
| 全部失败不发布 `server.reloaded` | 订阅全局流；只请求失败的 `mcp` | `fn reload_does_not_publish_reloaded_event_when_all_types_fail()` | sdv | 状态 `500`；全局流在窗口内没有 `server.reloaded` `[D1-3 第 7 步]` |
| dispose 鉴权 | 无 `Authorization` | `fn dispose_requires_write_authorization()` | sdv | `401`，`type = https://codeagent/errors/permission_denied`，`code = permission_denied`，`detail = Bearer token required`，插件未收到调用 `[crates/core/bootstrap/src/service/access.rs:686-700]` |
| 显式目录透传与响应 | 查询 `directory = D:/workspace/demo`，插件返回 `aborted_sessions = 1` | `fn dispose_dispatches_event_and_returns_true()` | sdv | 插件收到该目录；`200`，响应体 `true` `[instanceDisposeRuntime-cac.ts:36-55]` |
| 缺省目录回退 | 查询 `directory=`（空）与 `workspace=%20%20`（空白） | `fn dispose_without_directory_uses_working_directory()` | sdv | 插件收到的目录等于 `std::env::current_dir()`，`workspace = None` `[instanceDisposeRuntime-cac.ts:60-67]` |
| `workspace` 透传到事件 | 查询带 `workspace = ws-1` | `fn dispose_passes_workspace_in_event()` | sdv | 插件收到 `workspace = Some("ws-1")` `[docs/server-reload-and-instance-dispose.md:414-422]` |
| 多个响应者结果累加 | 两个插件分别返回 `aborted_sessions = 1` 与 `closed_sessions = 2` | `fn dispose_sums_participant_results()` | sdv | 两个插件各收到一次派发；响应 `true` `[docs/server-reload-and-instance-dispose.md:414-434]` |
| 无订阅者仍返回 `true` | 不挂载订阅插件 | `fn dispose_without_participant_returns_true()` | sdv | `200`，响应体 `true` `[instance-cac.ts:10-15]` |
| 回调失败仍返回 `true` | 插件回调返回错误 | `fn dispose_returns_true_when_participant_callback_fails()` | sdv | `200`，响应体 `true` `[instance-cac.ts:10-15]` |
| 未绑定生命周期上下文 | 用 `core_bootstrap::router(ServerState::default())` 直接调用 dispose | `fn dispose_without_lifecycle_context_returns_true()` | sdv | `200`，响应体 `true` `[instance-cac.ts:10-15]` |
| 全局流收到 `server.instance.disposed` | 订阅全局流后调用 v1 dispose | `fn dispose_publishes_instance_disposed_event()` | sdv | 收到 `type = server.instance.disposed`，`properties.directory = "D:/workspace/demo"`，`properties.reason = "instance.dispose"`，无 `workspace` `[docs/sse-event-bus.md 全局白名单]` |
| 事件包含 `workspace` | 订阅全局流后以 `workspace = ws-1` 调用 dispose | `fn dispose_publishes_workspace_in_event()` | sdv | 事件 `properties.workspace = "ws-1"` `[docs/server-reload-and-instance-dispose.md:424-430]` |
| 实例流不接收 disposed 事件 | 同时订阅 `D:/workspace/demo` 的实例流与全局流，只处置 `demo` | `fn dispose_event_is_not_delivered_to_instance_streams()` | sdv | 全局流收到事件；实例流在短暂窗口内没有该事件 `[D1-8]` |

## Review Focus

1. 非法枚举值：`{"scope":"team"}` 或 `{"types":["hooks"]}`。期望 axum `Json` 拒绝并返回 `422`，不派发事件；这是与旧版 `400` 的已接受差异（D1-4）。由任务 1.1 的 `reload_rejects_invalid_enum_values` 覆盖。
2. 不存在或未规范化的 `directory`：`?directory=D:/workspace/missing`。期望原样透传给订阅者，转发层不 canonicalize、不返回 `4xx`。由任务 1.1 的 `reload_passes_scope_directory_and_workspace` 覆盖。
3. `types` 中重复出现同一类型：`["skills","skills"]`。期望只派发一次、`results` 只有一项。由任务 1.1 的 `reload_dispatches_each_type_and_collects_results` 覆盖。
4. dispose 同时带 `directory` 与 `workspace`：期望两者都进入事件与 SSE 载荷，转发层不把 workspace 解析成目录。由任务 1.2 的 `dispose_publishes_workspace_in_event` 覆盖。
5. `directory=`、`workspace="  "` 等空白参数：期望归一化为缺省，dispose 回退到进程工作目录。由任务 1.2 的 `dispose_without_directory_uses_working_directory` 覆盖。
