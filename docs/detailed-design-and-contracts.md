# CodeAgent 详细设计与接口契约

## 详细设计

本文在总体架构和插件运行时语义基础上，展开 CodeAgent 的模块、接口、状态、数据和协议设计。

### 设计基线

- 单用户本机服务
- `cordis-rs` 为目标运行时入口，直接托管 `KernelPlugin`、应用编排、可信能力、`PluginManagerPlugin` 和宿主插件
- 最小执行核心可独立运行，应用编排将已选模型、工具和可选上下文能力注入每个 Turn
- 可信内建 Rust 插件提供权限门禁和持久化 Service
- 第三方插件运行在 Wasmtime 或独立 Worker
- 动态插件协议使用 Protobuf/gRPC
- 状态后端首版采用 SQLite
- 客户端使用 HTTP `/api/v1`、WebSocket 和 SSE

### 设计顺序

详细设计按两个阶段展开。第一阶段冻结接口和数据模型，第二阶段基于已冻结的契约展开执行流程和异常流程。

```text
第一阶段：接口与数据模型
→ Service / Event / Plugin API
→ 客户端 API 与事件 Envelope
→ Plugin Manifest 与动态协议消息
→ Session / Turn / Event / Invocation 数据模型
→ 版本、错误和权限模型

第二阶段：流程与运行行为
→ Agent Kernel 执行循环
→ 插件装配和 Cordis 生命周期
→ 工具调用和审批流程
→ 蓝绿升级和回滚
→ 服务端恢复和未知副作用对账
→ 观测、故障注入和部署流程
```

### 设计章节

1. Service、Event 和 Plugin API
2. Session、Turn、Event 和 Invocation 数据模型
3. 版本、错误、权限和资源预算模型
4. 模块和 crate 设计
5. Agent Kernel 执行循环
6. 插件 Manifest 与装配
7. 动态插件管理器
8. WASM 与 Worker Host
9. 持久化和恢复
10. 客户端 API 与事件投影
11. 工具调用和 Provider 流程
12. 升级、回滚和兼容性
13. 观测、测试和部署

### 详细设计覆盖要求

每个详细设计主题都必须给出模块职责、公共方法、输入输出、状态迁移、错误处理、时序图、持久化边界和可观测字段。接口、持久化和插件专门文档已经展开这些内容，具体实现依赖和代码结构按照已确认的架构决策冻结。

### 第一阶段交付物

第一阶段先完成以下可评审成果。

- `core-contracts` 的 Trait、DTO、错误和版本定义。
- Session、Message、Turn、Invocation、Event、Snapshot、Checkpoint 和 Cursor 数据模型。
- SQLite 核心表、唯一约束、乐观并发控制和事务边界。
- Policy 决策、审批状态和执行门禁模型。
- 事件分类、流式投影、游标、背压和统一错误模型。
- Session、Turn、Plugin Call 和 Executor Call 的资源预算。
- 单用户本机服务的认证、设备注册和请求授权。
- Plugin Manifest、Service Descriptor、Tool Descriptor 和 Provider Request 模型。
- `/api/v1` HTTP API、WebSocket/SSE 事件 Envelope 和统一错误对象。
- Protobuf/gRPC Worker 消息模型。
- SQLite Schema、迁移记录和调用账本约束。

第一阶段通过评审后，再展开 Kernel 循环、插件装配、审批、恢复、蓝绿升级和异常流程。


## 接口与契约设计

本文定义详细设计使用的稳定契约边界。具体 Rust trait 签名、序列化字段和错误枚举在实现设计阶段展开。

### 契约分层

| 契约 | 使用方 | 内容 |
|---|---|---|
| Plugin Contract | Runtime、内建插件 | prepare、apply、依赖声明、资源清理 |
| Service Contract | Kernel、应用层、插件 | 能力发现、调用、版本和错误 |
| Event Contract | Runtime、应用层、消费端 | 类型、作用域、顺序、游标和订阅 |
| Turn Contract | 应用层、Kernel、消费端 | 输入、状态、结果、取消和恢复 |
| Worker Contract | 插件管理器、Worker | 握手、能力、调用、取消、健康和迁移 |

### 对外传输

服务端同时提供 WebSocket 和 SSE。WebSocket 用于双向控制、审批响应、实时模型流和工具进度。SSE 用于只读事件订阅、断线续传和轻量消费端接入。HTTP 接口负责创建请求、查询快照和提交控制命令。两种事件通道共享事件 ID、持久事件 sequence、持久 cursor、持久性标记和权限模型，实时信号使用连接内 stream_sequence。

### 通用调用字段

跨模块调用统一携带 request_id、trace_id、deadline 和 cancellation_token。涉及会话、Turn、插件或副作用时分别附带 session_id、turn_id、plugin_id、plugin_version 和 idempotency_key，查询类调用不强制携带无关字段。调用结果包含 status、payload、error、usage、duration 和 side_effect_state。

### 对外 DTO 字段基线

| DTO | 必填字段 | 约束 |
|---|---|---|
| `CreateSession` | `request_id`、`idempotency_key`、`workspace_id`、`title`、`config_profile` | 工作区必须属于当前主体 |
| `SubmitTurn` | `request_id`、`idempotency_key`、`session_id`、`input`、`client_capabilities` | Session 必须处于可接纳状态，队列满时返回 `queue_full` |
| `ApprovalDecision` | `request_id`、`idempotency_key`、`approval_id`、`decision`、`turn_state_version` | 只能响应当前主体绑定且未过期的审批 |
| `EventEnvelope` | `event_id`、`event_type`、`event_version`、`durability`、`session_id`、`payload` | 持久事件额外包含 `sequence` 和 `cursor`，实时信号包含 `stream_sequence` |
| `ErrorObject` | `type`、`title`、`status`、`code`、`detail`、`request_id`、`retryable`、`retry_after`、`details` | 不得包含密钥、完整提示词或未脱敏输出 |

JSON Schema Registry 为每个 DTO 分配稳定的 schema ID 和版本。首版文件布局固定为 `contracts/schemas/codeagent/v1/{common,plugin,worker,client}/`，文件名使用消息名加 `.schema.json`。Protobuf 消息复用相同语义，但保留独立的字段编号和兼容规则。发布包必须同时包含 Schema Registry、Protobuf 描述集和校验摘要。

### 契约错误分类

```text
validation
permission_denied
approval_required
timeout
cancelled
unavailable
not_found
rate_limited
queue_full
resource_exhausted
conflict
version_incompatible
state_migration_failed
side_effect_unknown
internal
```

### 兼容规则

- Service 和 Event 使用显式版本。
- 新增字段必须可选或提供默认处理。
- 删除字段或改变语义需要提升主版本。
- Worker 协议必须在握手阶段协商版本。
- 客户端 API 和内部 Service 不共享内部 Rust 类型。

### 公共 Trait 契约

公共 Rust Trait 可使用原生 `async fn` 实现。进程内异步类型擦除使用封装 Future，Worker 和 WASI 使用各自的宿主协议边界。

| 契约 | 定义 |
|---|---|
| `Plugin` | [运行时 Rust 公共接口](plugin-runtime-architecture.md#19-rust-公共接口) |
| `ModelProvider`、`Tool`、`Policy` | [能力契约](detailed-design-contracts-protocols.md#42-capability-traits) |
| 生产持久化 Service 与整库替换草案 | [存储契约](detailed-design-contracts-protocols.md#43-store-traits) |

Worker 边界使用封装层转换为 Protobuf/gRPC 请求和响应。公共 Trait 的错误类型在应用边界转换为统一错误对象，保留 category、code、message、retryable、request_id 和 details 字段。

### 公共类型与错误枚举

```rust
type SessionId = String;
type TurnId = String;
type PluginId = String;
type Version = i64;

enum TurnState {
    Created, Admitted, Running, WaitingApproval, Committing,
    Completed, Failed, Cancelled, Suspended, Recovering, Reconcile,
}

enum ErrorCategory {
    Validation, PermissionDenied, ApprovalRequired, Timeout, Cancelled,
    Unavailable, NotFound, RateLimited, QueueFull, ResourceExhausted,
    Conflict, VersionIncompatible, StateMigrationFailed,
    SideEffectUnknown, Internal,
}

struct CallContext {
    request_id: String,
    trace_id: String,
    deadline: Instant,
    cancellation_token: CancellationToken,
    session_id: Option<SessionId>,
    turn_id: Option<TurnId>,
    plugin_id: Option<PluginId>,
    plugin_version: Option<String>,
    idempotency_key: Option<String>,
}
```

`ErrorCategory` 是跨 crate 的稳定枚举，网络层再映射为 JSON `code` 和 HTTP 状态。新增枚举值必须允许旧客户端按未知错误处理，删除或改变既有语义需要协议主版本升级。

### 应用层公共方法

```rust
async fn create_session(input: CreateSession) -> AppResult<SessionView>;
async fn submit_turn(input: SubmitTurn) -> AppResult<TurnHandle>;
async fn cancel_turn(turn_id: TurnId, reason: CancelReason) -> AppResult<CancelOutcome>;
async fn resume_turn(turn_id: TurnId) -> AppResult<TurnHandle>;
async fn approve_action(input: ApprovalDecision) -> AppResult<ApprovalOutcome>;
async fn get_snapshot(session_id: SessionId) -> AppResult<SessionSnapshot>;
async fn recover_pending_turns() -> AppResult<RecoveryReport>;
async fn upgrade_plugin(input: PluginUpgrade) -> AppResult<UpgradeReport>;
async fn rollback_plugin(input: PluginRollback) -> AppResult<RollbackReport>;
```

应用层方法负责权限校验、幂等键、状态前置条件、持久事实提交和事件投影。Kernel、插件和存储实现不能直接调用这些入口绕过应用层协调。

### Kernel 公共方法

```rust
async fn run_turn(input: KernelTurnInput, ctx: KernelContext) -> KernelOutcome;
async fn continue_turn(checkpoint: TurnCheckpoint, ctx: KernelContext) -> KernelOutcome;
async fn dispatch_tool_call(call: ToolCall, ctx: ToolContext) -> ToolResult;
async fn cancel_execution(reason: CancelReason) -> CancelOutcome;
```

这些方法描述目标执行边界。`KernelPlugin` 发布 `KernelService`，核心接收应用编排提供的类型化能力接口，负责循环、预算和取消。应用编排负责 Turn 状态迁移、持久提交、恢复协调及能力版本固定。独立运行只需输入和可用模型接口，工具目录可为空。

### 插件管理器和 Host 方法

```rust
async fn discover_plugins(source: PluginSource) -> ManagerResult<Vec<PluginDescriptor>>;
async fn install_plugin(package: PluginPackage) -> ManagerResult<InstallReport>;
async fn verify_manifest(manifest: PluginManifest) -> ManagerResult<VerifiedPlugin>;
async fn resolve_dependencies(input: LoadRequest) -> ManagerResult<LoadPlan>;
async fn start_plugin(input: StartPlugin) -> ManagerResult<PluginHandle>;
async fn enable_plugin(plugin: PluginId) -> ManagerResult<PluginState>;
async fn disable_plugin(plugin: PluginId, mode: DisableMode) -> ManagerResult<PluginState>;
async fn health_check(plugin: PluginId) -> ManagerResult<HealthReport>;
async fn drain_plugin(plugin: PluginId, deadline: Deadline) -> ManagerResult<DrainReport>;
async fn route_version(input: RouteChange) -> ManagerResult<RouteVersion>;
async fn revoke_plugin(input: PluginRevocation) -> ManagerResult<RevocationReport>;
async fn migrate_plugin_state(input: StateMigration) -> ManagerResult<MigrationReport>;
async fn rollback_plugin(input: PluginRollback) -> ManagerResult<RollbackReport>;
```

目标中管理方法由 `PluginManagerPlugin` 发布的 `PluginManagerService` 承载。宿主是同级 Cordis 插件。Worker Host 还需要提供 handshake、capabilities、invoke、invoke_stream、cancel、migrate_state 和 shutdown。WASM Host 使用 Wasmtime Adapter，Worker Host 使用 Protobuf/gRPC。

Worker Protobuf 的最小消息集合如下。

| 消息 | 核心字段 |
|---|---|
| `HandshakeRequest` | `plugin_id`、`plugin_version`、`host_api_range`、`runtime_kind`、`protocol_version`、`capability_digest` |
| `InvokeRequest` | `request_id`、`trace_id`、`session_id`、`turn_id`、`capability`、`input`、`deadline`、`idempotency_key` |
| `InvokeResponse` | `request_id`、`status`、`output`、`error`、`usage`、`duration`、`side_effect_state` |
| `InvokeChunk` | `request_id`、`stream_sequence`、`chunk`、`terminal_status`、`resume_token` |
| `CancelRequest` | `request_id`、`cancellation_token`、`reason` |
| `HealthReport` | `status`、`protocol_version`、`capabilities`、`concurrency`、`error_rate`、`latency`、`resource_usage` |
| `StateMigrationRequest` | `plugin_id`、`from_version`、`to_version`、`state_digest`、`deadline` |

所有消息使用 `codeagent.v1.*` 包，新增字段只能使用可选字段编号，删除或改变语义必须新增协议主版本。


## 核心数据模型

### 标识对象

| 对象 | 标识 | 说明 |
|---|---|---|
| User | `user_id` | 单用户本机服务中的本机主体 |
| Workspace | `workspace_id` | 文件、命令和凭据的权限边界 |
| Session | `session_id` | 对话和任务事实的容器 |
| SessionBranch | `branch_id` | Session 的独立实验分支 |
| Turn | `turn_id` | 一次输入驱动的执行过程 |
| Invocation | `invocation_id` | 模型、工具、审批或执行器调用 |
| QueueEntry | `queue_entry_id` | Session 串行队列中的已接纳请求 |
| Plugin | `plugin_id` + version | 插件软件版本 |
| Event | `event_id` + optional sequence | 持久事实或实时投影 |
| Cursor | `cursor` | 消费端事件位置 |
| Checkpoint | `checkpoint_id` | 可恢复执行点 |

### Turn 核心字段

```text
turn_id
session_id
state
state_version
input_message_id
plugin_versions
config_snapshot_id
secret_reference_versions
budget_snapshot
active_invocation_id
checkpoint_id
created_at
updated_at
completed_at
```

### Invocation 核心字段

```text
invocation_id
turn_id
kind
plugin_id
plugin_version
idempotency_key
request_digest
phase
side_effect_state
retry_count
started_at
completed_at
result_reference
error_category
```

### 事件 Envelope

持久事件和客户端投影共享 event_id、event_type、event_version、session_id、turn_id、occurred_at 和 payload。持久领域事实额外包含每个 Session 独立递增的 `sequence` 和 `cursor`。实时信号不填写持久 `sequence` 或 `cursor`，使用独立的连接内 `stream_sequence`，可以合并或丢失，也不能替代持久事实。

```text
EventCursor {
    session_id
    durable_sequence
    snapshot_id
}
```

游标过期、删除或与 Session 不匹配时返回新的 Session 快照和游标。实时连接断开后不要求重放已经发送的 `stream_sequence`。

大字段采用摘要和引用模式。SQLite 保存内容摘要、大小、媒体类型、哈希和存储引用，完整模型输出、工具产物和附件写入受控文件存储。引用必须绑定 Session、Turn、主体和权限范围。


## 状态机设计

### Turn 状态机

```text
Created → Admitted → Running → Committing → Completed
                     │    │          │          │
                     │    └────────→ WaitingApproval
                     │               │          └→ Failed
                     └───────────────┴────────────→ Cancelled
Running / WaitingApproval / Committing → Suspended
Failed / Cancelled / Suspended → Recovering
Recovering → Running | Reconcile | Suspended | Failed
Reconcile → Running | Suspended | Failed
```

每次状态迁移需要写入状态版本、迁移原因、操作者、插件版本集合和事件序号。状态迁移必须幂等，重复请求不能产生重复事实。

同一 Session 的输入采用串行队列。当前 Turn 未进入终态时，后续输入进入队列。队列中的请求按接纳顺序分配 Turn，取消、拒绝和幂等重复请求也写入对应事实。

### 插件实例状态

```text
Prepared → Loading → Active
Loading → Pending | Failed
Active → Updating | Unloading
Updating → Active | Failed
Unloading → Disposed
```

Cordis Fiber 状态负责进程内运行身份。插件软件版本、Worker 版本和 Turn 版本固定信息由应用层持久化。

### Worker 状态

```text
Discovered → Verified → Starting → Healthy
Healthy → Draining → Stopped
Healthy → Unhealthy → Restarting → Healthy
Verified → Rejected
```

升级时新 Worker 必须达到 Healthy 才能接收新请求。旧 Worker 进入 Draining 后不再接收新请求。

### 恢复状态

```text
SnapshotLoaded → EventsReplayed → InvocationChecked
InvocationChecked → Resume | Retry | Reconcile | Suspended
```

有外部副作用且结果未知的 Invocation 标记为 `OutcomeUnknown`，所属 Turn 进入 `Reconcile` 或 `Suspended`，不能直接重放。`OutcomeUnknown` 是 Invocation 的副作用结果状态，不是独立的 Turn 状态。

### 关键异常流程

审批流程遵循以下顺序。

```text
工具 Schema 校验 → Policy 决策
→ RequireApproval → 持久化 ApprovalRequested
→ 消费端提交决定 → 校验主体、版本和过期时间
→ 持久化 Approved/Denied → 继续调用或结束 Turn
```

服务端恢复遵循以下顺序。

```text
打开 SQLite → 校验迁移和备份
→ 启动可信状态插件 → 加载 Session 快照
→ 回放领域事实 → 检查 Invocation Ledger
→ 重建 Turn 租约 → Resume/Retry/Reconcile/Suspended
```

插件蓝绿升级遵循以下顺序。

```text
校验包和 Manifest → 启动候选版本 → 握手和健康检查
→ 固定新 Turn 路由 → 旧版本 Draining
→ 排空或按 60 秒超时暂停 → 完成切换或回滚
```


## 统一错误模型

### 错误结构

```text
category
code
message
retryable
request_id
plugin_id
plugin_version
operation
details
cause_reference
```

### 统一错误分类

| 分类 | 含义 | 默认处理 |
|---|---|---|
| validation | 请求或配置不合法 | 拒绝并返回字段错误 |
| permission_denied | 权限不足 | 终止当前调用 |
| approval_required | 需要审批 | Turn 进入 WaitingApproval |
| timeout | 超过 deadline | 取消调用或按策略重试 |
| cancelled | 主动取消 | 释放资源并记录事实 |
| unavailable | 依赖不可用 | 退避重试或暂停 |
| not_found | 资源不存在或已被删除 | 返回资源级错误 |
| rate_limited | 超过 Token Bucket 限制 | 按 `retry_after` 重试 |
| queue_full | Session 队列达到上限 | 等待容量释放后重试 |
| resource_exhausted | 预算或资源额度耗尽 | 终止当前操作或进入维护 |
| conflict | 版本或状态冲突 | 重新读取状态后处理 |
| version_incompatible | 协议、插件或数据版本不兼容 | 拒绝加载或进入维护 |
| state_migration_failed | 插件或数据状态迁移失败 | 回滚并进入维护 |
| side_effect_unknown | 副作用结果未知 | 进入对账或人工处理 |
| internal | 未分类内部错误 | 记录 Trace 并终止当前操作 |

错误对象不能携带凭据、完整提示词或未脱敏工具输出。

### HTTP 状态映射

| 错误分类 | HTTP 状态 | 重试条件 |
|---|---:|---|
| `validation` | 400 | 修正请求后重试 |
| `not_found` | 404 | 确认资源标识后重试 |
| `permission_denied` | 403 | 权限变化后重试 |
| `approval_required` | 202 | 提交审批后继续 |
| `conflict` | 409 | 重新读取资源版本后重试 |
| `rate_limited`、`queue_full`、`resource_exhausted` | 429 | 按 `retry_after` 或资源恢复状态重试 |
| `unavailable`、`timeout` | 503、504 | 按 `retry_after` 和 deadline 重试 |
| `version_incompatible`、`state_migration_failed` | 409、503 | 升级、回滚或进入维护 |
| `cancelled` | 499 | 不自动重试 |
| `side_effect_unknown` | 409 | 先对账，不直接重放 |
| `internal` | 500 | 仅使用新的 request_id 重试 |

每个错误都返回 `request_id`。可重试错误额外返回 `retry_after`，客户端不能根据 HTTP 状态自行推断副作用是否已经执行。


## 资源预算设计

### 预算层级

```text
服务端 → Session → Turn → Plugin Call → Executor Call
```

### 预算维度

| 维度 | 说明 |
|---|---|
| time | 总执行时间和单调用 deadline |
| tokens | 输入、输出和缓存 token |
| cost | Provider 费用估算 |
| steps | 模型循环步数 |
| tool_calls | 工具调用次数 |
| concurrency | 同时执行的调用数 |
| storage | 会话、事件和附件占用 |

预算在 Turn 创建时生成快照。每次调用提交前检查剩余预算，扣减结果写入 TaskStateStore。预算超限时立即停止当前 Turn，取消可取消的在途调用，记录超限事实并释放未使用的并发额度。已产生的用量不能回退。

首版默认 deadline 由运维文档统一定义。Turn 总 deadline 为 30 分钟，Provider 单次调用为 120 秒，Tool/Executor 单次调用为 60 秒，插件健康探测为 10 秒。插件可以声明更短的限制，不能通过普通 Profile 放宽安全关键调用的上限。


## SQLite Schema 设计

### 核心表

```text
sessions
workspaces
session_branches
messages
turns
invocations
queue_entries
events
snapshots
checkpoints
approval_requests
notifications
notification_acknowledgements
plugin_versions
plugin_packages
plugin_revocations
config_snapshots
event_cursors
attachments
attachment_references
attachment_gc_jobs
audit_records
devices
access_tokens
memory_documents
memory_documents_fts
schema_migrations
```

### 约束

- `session_id`、`turn_id`、`invocation_id` 和 `event_id` 唯一。
- `sessions.workspace_id` 必须引用工作区，分支、消息、Turn、事件和附件引用必须归属同一 Session。
- `events(session_id, sequence)` 唯一，保证每个 Session 内独立顺序。
- `queue_entries(session_id, queue_sequence)` 唯一，队列上限为 8。
- Turn 提交和控制请求的 `idempotency_key` 在主体、Session 和操作类型作用域内唯一。
- Turn 状态迁移使用 `state_version` 乐观并发控制。
- 所有时间使用 UTC。
- 大型模型输出、工具产物和附件使用本地受控文件引用，表中保存摘要、大小、媒体类型和哈希。

首版 DDL 至少冻结以下主键、外键和索引字段。

| 表 | 关键字段 | 关键索引或约束 |
|---|---|---|
| `workspaces` | `workspace_id`、`owner_id`、`root_path`、`policy_snapshot_id` | `owner_id` 组合索引 |
| `sessions` | `session_id`、`workspace_id`、`state`、`state_version`、`retention_until` | `workspace_id` 外键 |
| `session_branches` | `branch_id`、`session_id`、`parent_branch_id`、`fork_event_id` | Session 内分支唯一 |
| `turns` | `turn_id`、`session_id`、`state`、`state_version`、`plugin_versions`、`config_snapshot_id` | Session 状态查询索引 |
| `queue_entries` | `queue_entry_id`、`session_id`、`queue_sequence`、`idempotency_key`、`state` | `(session_id, queue_sequence)` 唯一 |
| `invocations` | `invocation_id`、`turn_id`、`phase`、`idempotency_key`、`side_effect_state` | 作用域幂等唯一 |
| `events` | `event_id`、`session_id`、`sequence`、`event_type`、`payload_json`、`payload_digest`、`payload_reference` | `(session_id, sequence)` 唯一 |
| `event_cursors` | `cursor_id`、`session_id`、`durable_sequence`、`snapshot_id` | Session 内游标唯一 |
| `audit_records` | `audit_id`、`subject_id`、`action`、`decision`、`details_digest` | 追加写入，禁止更新 |
| `access_tokens` | `token_id`、`token_hash`、`device_id`、`instance_epoch`、`expires_at`、`revoked_at` | `token_hash` 唯一 |
| `devices` | `device_id`、`owner_id`、`keychain_reference`、`registered_at`、`revoked_at` | 主体和设备组合唯一 |
| `plugin_packages` | `package_id`、`plugin_id`、`plugin_version`、`manifest_digest`、`signature_digest`、`storage_reference` | 插件版本和签名摘要唯一 |

`messages`、`attachments`、`attachment_references`、`attachment_gc_jobs`、`approval_requests`、`notifications`、`plugin_versions`、`plugin_packages`、`config_snapshots`、`memory_documents`、`memory_documents_fts` 和 `schema_migrations` 按同一命名规则补充外键、保留期和删除策略。`memory_documents_fts` 使用 FTS5 Unicode61 tokenizer，并通过应用层事务保持索引同步。

核心迁移的 SQL 基线如下。实际迁移文件必须为每个版本单独保存，并由 `sqlx migrate` 校验。

```sql
CREATE TABLE workspaces (
    workspace_id TEXT PRIMARY KEY,
    owner_id TEXT NOT NULL,
    root_path TEXT NOT NULL,
    policy_snapshot_id TEXT NOT NULL,
    created_at TEXT NOT NULL,
    UNIQUE (owner_id, root_path)
);

CREATE TABLE sessions (
    session_id TEXT PRIMARY KEY,
    workspace_id TEXT NOT NULL REFERENCES workspaces(workspace_id),
    state TEXT NOT NULL,
    state_version INTEGER NOT NULL,
    retention_until TEXT NOT NULL,
    created_at TEXT NOT NULL,
    updated_at TEXT NOT NULL,
    archived_at TEXT
);

CREATE TABLE session_branches (
    branch_id TEXT PRIMARY KEY,
    session_id TEXT NOT NULL REFERENCES sessions(session_id),
    parent_branch_id TEXT REFERENCES session_branches(branch_id),
    fork_event_id TEXT NOT NULL,
    config_snapshot_id TEXT NOT NULL,
    plugin_versions_json TEXT NOT NULL,
    created_at TEXT NOT NULL,
    UNIQUE (session_id, branch_id)
);

CREATE TABLE turns (
    turn_id TEXT PRIMARY KEY,
    session_id TEXT NOT NULL REFERENCES sessions(session_id),
    branch_id TEXT NOT NULL REFERENCES session_branches(branch_id),
    state TEXT NOT NULL,
    state_version INTEGER NOT NULL,
    input_message_id TEXT NOT NULL,
    config_snapshot_id TEXT NOT NULL,
    plugin_versions_json TEXT NOT NULL,
    secret_reference_versions_json TEXT NOT NULL,
    budget_snapshot_json TEXT NOT NULL,
    active_invocation_id TEXT,
    checkpoint_id TEXT,
    created_at TEXT NOT NULL,
    updated_at TEXT NOT NULL,
    completed_at TEXT
);

CREATE TABLE events (
    event_id TEXT PRIMARY KEY,
    session_id TEXT NOT NULL REFERENCES sessions(session_id),
    turn_id TEXT REFERENCES turns(turn_id),
    sequence INTEGER NOT NULL,
    event_type TEXT NOT NULL,
    event_version INTEGER NOT NULL,
    payload_json TEXT,
    payload_digest TEXT NOT NULL,
    payload_reference TEXT,
    occurred_at TEXT NOT NULL,
    UNIQUE (session_id, sequence)
);

CREATE VIRTUAL TABLE memory_documents_fts USING fts5(
    content,
    content='memory_documents',
    content_rowid='rowid',
    tokenize='unicode61'
);
```

该 SQL 是核心表基线，队列、Invocation、附件、审计、通知和插件包的完整 DDL 见 [持久化详细设计](detailed-design-persistence-recovery.md)。迁移必须启用外键约束、WAL 和 busy timeout。删除 Session 使用应用层事务加附件垃圾回收队列，不能依赖数据库级联删除直接清理文件。

### 事务边界

创建 Turn 和队列接纳在同一事务中完成。每次状态迁移、领域事实追加和调用账本更新必须在同一事务中提交。游标更新是消费端独立事务，不能阻塞 Turn 提交。工具调用意图必须先独立提交，再允许执行外部副作用，结果事实与 Turn 状态推进在一个后续事务中提交。

### 迁移

迁移由 `sqlx migrate` 管理。每个迁移包含版本号、描述和校验摘要，迁移成功后写入 `schema_migrations`。

SQLite 脚本按数字前缀顺序执行。迁移文件清单见[持久化与恢复详设的迁移章节](detailed-design-persistence-recovery.md#迁移和回滚)。每个迁移都必须支持在备份恢复后的数据库上重复校验，失败时停止后续迁移并进入维护状态。


## SQLite 并发设计

### 连接和事务

服务端使用单一写入协调器和受控读连接。领域事实、Turn 状态和调用账本使用短事务，避免长时间持有写锁。

### 并发控制

Turn 和 Session 使用版本字段执行乐观并发控制。写入版本不匹配时返回 conflict，由应用层重新读取快照和状态后决定重试或拒绝。

短暂写锁冲突执行有限次数的退避重试。超过阈值后返回 `conflict`，由应用层决定重试、排队或进入维护流程，不无限等待数据库锁。

### WAL

SQLite 使用 WAL 以支持读写并行。WAL 归档、快照和备份不能破坏当前写入事务。磁盘空间不足时停止新 Turn 并进入维护告警。

状态面板、客户端查询和恢复扫描使用受控读连接池，最大 8 个读连接。文件库按 Profile 的 `storage.sqlite_read_connections` 配额按需打开只读连接。一次读请求的排队和 SQL 执行共用 5 秒预算，空闲连接超过 60 秒后在下次借用时回收。跨语句查询使用同一个读事务。内存库和经过校验的只读维护副本继续使用各自的单连接。


## 策略与审批设计

### 实现方式

首版使用 Rust 内置规则引擎。规则随服务端代码发布和版本化，编译为受控的 Rust 策略对象，由应用层在执行前调用。核心策略更新需要服务端升级和回滚，策略对象不能访问外部副作用。YAML Profile 只配置非核心参数，不能替换核心授权逻辑。

### 决策输入

Policy 接收主体、工作区、会话、Turn、插件、能力、资源、动作、参数摘要和预算状态。

### 决策结果

```text
Allow
Deny(reason)
RequireApproval(approval_id, expires_at)
```

决策结果需要记录 policy_version、rule_id、subject、resource、action、parameter_digest 和 created_at。

### 审批状态

```text
Requested → Approved
Requested → Denied
Requested → Expired
Requested → Cancelled
```

审批只授权指定的插件、能力、参数摘要和有效期。审批结果不能自动扩展到其他 Turn 或其他参数。

### 门禁位置

工具 Schema 校验、Policy 判断和审批检查都在执行器提交前完成。插件不能通过直接访问 Executor 绕过门禁。


## 配置 Schema 设计

### 配置对象

```text
server
transport
runtime
plugins
profiles
storage
session
rate_limit
backup
security
observability
budgets
```

首版默认 Profile 的关键值如下。安全参数只能由更严格的配置覆盖。

```yaml
transport:
  bind: [127.0.0.1, "::1"]
  api_prefix: /api/v1
  websocket: true
  sse: true
runtime:
  turn_deadline_seconds: 1800
  provider_call_deadline_seconds: 120
  tool_call_deadline_seconds: 60
  health_probe_deadline_seconds: 10
  maintenance_drain_timeout_seconds: 60
  memory_retrieval_enabled: false
  artifact_tool_enabled: false
  plugin_health:
    window_seconds: 300
    error_rate_percent: 5
    p95_baseline_multiplier: 2
    cooldown_seconds: 60
storage:
  sqlite_read_connections: 8
  snapshot_fact_threshold: 100
  snapshot_size_threshold_bytes: 10485760
session:
  queue_limit: 8
  retention_days: 90
rate_limit:
  token_bucket_capacity: 20
  token_bucket_refill_per_second: 5
backup:
  local_time: "03:00"
  retention_days: 30
```

### 插件配置

```yaml
plugins:
  model_provider:
    enabled: true
    implementation: builtin.default
    config: {}
  filesystem_tool:
    enabled: true
    implementation: builtin.filesystem
    replace_policy: fixed
```

配置解析后必须附带来源文件、字段路径、Schema 版本和快照 ID。敏感值使用 Secret 引用，不允许直接写入 YAML。

Schema 采用严格模式。未知字段、未知插件配置项和未知 Profile 字段直接报告错误，相关插件不启动。其他不依赖该插件的能力可以继续启动，并在健康状态中报告被禁用的原因。

### 更新策略

每个字段声明 `hot_update`、`fiber_update` 或 `era_replace`。影响权限、依赖、Service Realm 或执行边界的字段不能标记为 `hot_update`。


## 配置快照设计

### 快照字段

```text
snapshot_id
source_files
source_digests
schema_versions
enabled_plugins
plugin_implementations
permission_profile
budget_profile
created_at
```

### 使用范围

Session 创建时保存基础配置快照。Turn 创建时保存完整有效配置快照。活动 Turn 始终使用自己的快照，后续 YAML 更新只影响新 Turn 或符合 hot-update 规则的字段。

### 快照回滚

回滚创建新的配置快照，不覆盖历史快照。回滚前重新执行严格 Schema、权限、依赖和插件更新策略检查。


## 配置审计设计

### 审计内容

配置修改记录配置路径、旧值摘要、新值摘要、来源层级、Schema 版本、操作者、时间、是否 hot-update、触发的 Fiber 操作和结果。

### 敏感配置

Secret 引用只记录名称和版本，不记录密钥值。配置摘要使用哈希，避免通过审计还原敏感内容。

### 审计回滚

配置快照可以回滚到上一份完整配置快照。回滚需要重新执行 Schema、权限、依赖和更新策略检查，并写入新的配置变更事实。字段级回滚不能绕过完整快照校验。


## 代码模块设计

### 工具链和网络栈

服务端 HTTP、WebSocket 和 SSE 使用 Axum。Protobuf/gRPC 使用 `prost` 和 `tonic`，消息包按 `codeagent.v1.common`、`codeagent.v1.plugin`、`codeagent.v1.worker` 和 `codeagent.v1.client` 拆分。

### Crate 划分

源码目录为 `apps/`、`crates/core/`、`crates/cordis/`、`crates/compatibility/`、`crates/common/`、根 `contracts/`、`profiles/`、`tests/`；消费端暂留 `clients/`，跨仓库拆分另开 MR，模块归属见 [开发视图](codeagent-architecture.md#372-开发视图)。现有 Workspace 成员在根 `Cargo.toml` 中声明。

| Crate | 责任 | 依赖边界 |
|---|---|---|
| `core-contracts` | 领域端口、标识、事件、Turn、错误和 DTO | 无工作区内依赖 |
| `core-services` | 不携带实现的进程内 Service 句柄 | `core-contracts`、`agent-runtime-activity`、`cordis-rs` |
| `core-wire` | 公开 HTTP、错误和原始事件 DTO | 无工作区内依赖 |
| `codeagent-plugin-agent-runtime` | 独立执行核心及目标 `KernelPlugin` | `core-contracts`、`core-services`、`cordis-rs` |
| `codeagent-plugin-agent-runtime` | Session、Turn、队列、取消和应用协调 | `core-contracts`、`core-services`、`cordis-rs` |
| `codeagent-plugin-session-management` | SQLite、WAL、事件、快照、恢复扫描和 FTS5 | `core-contracts`、`agent-runtime-activity`、`core-services`、`cordis-rs` |
| `codeagent-plugin-authorization-and-approval` | 能力鉴权、权限白名单、Policy、风险和审批门禁 | `core-contracts`、`core-services`、`cordis-rs` |
| `codeagent-plugin-extension-management` | ZIP 插件包、Manifest、签名、版本和蓝绿切换 | `core-contracts`、`agent-plugin-package`、`agent-runtime-health`、`cordis-rs` |
| `agent-plugin-package` | 有界签名 ZIP 验证及不可伪造的验证结果 | `core-contracts` |
| `external-wire` | Worker V1 Protobuf 消息、gRPC 代码和描述符 | 无工作区内依赖 |
| `codeagent-plugin-sandbox-isolation` | 本机 Worker IPC、握手、调用、取消和资源状态 | `core-contracts`、`agent-runtime-health`、`core-services`、`core-services`、`external-wire`、`cordis-rs` |
| `codeagent-plugin-sandbox-isolation` | Wasmtime 模块与组件校验、燃料、内存、并发和时限 | `core-contracts`、`agent-plugin-package`、`agent-runtime-health`、`cordis-rs` |
| `codeagent-plugin-sandbox-isolation` | 受控执行适配和本机 Worker 进程生命周期 | `core-contracts`、`agent-plugin-package`、`core-services`、`core-services`、`external-wire`、`cordis-rs` |
| `codeagent-plugin-agent-runtime` | 启动恢复扫描、RecoveryPlan 和 AppState 重建 | `core-contracts`、`core-services`、`cordis-rs` |
| `core-bootstrap` | 本机装配、HTTP/SSE/WebSocket、持久事件、设备引导、插件清单、隔离宿主和维护 | `codeagent-plugin-agent-runtime`、`codeagent-plugin-authorization-and-approval`、`codeagent-plugin-background-jobs`、`codeagent-plugin-authorization-and-approval`、`codeagent-plugin-configuration-and-feature-flags`、`core-contracts`、`codeagent-plugin-sdk-integration`、`core-services`、`codeagent-plugin-agent-runtime`、`codeagent-plugin-sdk-integration`、`codeagent-plugin-sandbox-isolation`、`codeagent-plugin-identity-and-credentials`、`agent-local-credentials`、`codeagent-plugin-agent-runtime`、`codeagent-plugin-updates-and-operations`、`codeagent-plugin-sdk-integration`、`codeagent-plugin-observability-service`、`codeagent-plugin-extension-management`、`codeagent-plugin-memory-management`、`codeagent-plugin-model-providers`、`codeagent-plugin-security-checks`、`codeagent-plugin-tool-execution`、`codeagent-plugin-agent-runtime`、`agent-runtime-activity`、`codeagent-plugin-background-jobs`、`core-services`、`codeagent-plugin-session-management`、`codeagent-plugin-session-management`、`codeagent-plugin-session-management`、`codeagent-plugin-sandbox-isolation`、`core-wire`、`codeagent-plugin-sandbox-isolation`、`core-services`、`external-wire`、`cordis-rs` |
| `codeagent-plugin-configuration-and-feature-flags` | 严格 YAML Profile、覆盖校验、配置快照和变更策略 | `core-contracts`、`core-services`、`cordis-rs` |
| `cordis-rs` | 自研进程内 Plugin / Fiber、Service、Event 和代际资源管理 | 无工作区内依赖 |
| `codeagent-plugin-model-providers` | 本机回环 OpenAI-compatible Provider | `core-contracts`、`core-services`、`cordis-rs` |
| `agent-plugins-provider-*` | 其它模型或服务 Provider | 规划独立 Crate，依赖 contracts，不反向依赖 Server |
| `codeagent-plugin-tool-execution` | 工具 Schema、目录及显式处理器适配 | `core-contracts`、`core-services`、`cordis-rs` |
| `codeagent-plugin-memory-management` | SQLite FTS5 记忆读写和检索候选 | `core-contracts`、`core-services`、`cordis-rs` |
| `codeagent-plugin-security-checks` | 独立的风险规则建议 | `core-contracts`、`core-services`、`cordis-rs` |
| `agent-plugins-storage-*` | 其它 Storage 后端适配器 | 规划独立 Crate，必须复用 Storage Trait 和恢复约束 |
| `core-sdk` | 本机 Rust SDK、命令行、消息投影和公开协议适配 | `core-contracts`、`agent-local-credentials`、`core-wire` |
| `agent-client-tui` | 逐行终端会话、Turn 控制、答复和事件订阅 | `core-sdk`、`core-contracts`、`agent-local-credentials` |
| `agent-local-credentials` | CLI/TUI 及服务端受管入口共用的本机凭据库适配 | 无工作区内依赖 |

`agent-plugin-host` 是逻辑组件名称，由 `codeagent-plugin-sandbox-isolation`、`codeagent-plugin-sandbox-isolation` 和
`codeagent-plugin-sandbox-isolation` 承载。Web 工作台位于 `clients/web`，通过公开 HTTP API 和 SSE / WebSocket 消费事件。
`Capability Gateway` 是独立逻辑组件和独立 Crate，避免将审批、权限
和风险门禁重复实现到 Server、Executor 与 Plugin Manager 中。

### 依赖规则

- `core-contracts` 不依赖 `codeagent-plugin-agent-runtime`、`core-bootstrap` 或具体插件。
- Kernel 通过执行端口访问模型和工具能力，由应用侧装配并执行授权门禁。
- 插件实现不能反向依赖消费端。
- 网络 DTO 不直接复用内部状态结构。
- 动态插件 Host 不直接访问应用层数据库。
- Capability Gateway 不依赖 HTTP、SQLite 或具体插件实现，所有高风险调用先经过统一决策。
- `codeagent-plugin-agent-runtime` 只能通过 AppState 公共入口应用恢复计划，不能直接修改 Cordis Registry。

### Feature

Workspace 使用 Rust stable 最新版本。目标设计使用 Cargo Feature 裁剪内建插件和可选运行时能力，YAML Profile 用于运行时配置已编译能力。当前 `core-bootstrap` 将 Worker Host、WASM Host 和模型 Provider 列为普通依赖，当前声明的 Feature 为 `container-tests`。运行时能力是否启用按实际配置和装配入口决定。
