# CodeAgent 接口与协议详细设计

## 1. 文档目的

本文冻结编码前的接口、数据传输和协议约束。它与总体架构、插件系统和客户端交互文档配套，服务端、客户端、内建插件和外部 Worker 必须依据同一套字段、版本和错误语义实现。

首版基线如下。

- 单用户本机服务，服务端绑定 `127.0.0.1` 和 `::1`
- HTTP API 使用 `/api/v1`
- WebSocket 用于双向控制和实时信号
- SSE 用于只读事件订阅
- Worker 使用 Protobuf/gRPC
- 公共 Rust Trait 使用原生 `async fn`
- 动态边界使用协议适配，不传递 Rust trait 对象
- 持久事件按 Session 独立递增 sequence
- 实时信号使用连接内 `stream_sequence`

## 2. 契约分层

| 层级 | 契约 | 主要使用方 | 版本方式 |
|---|---|---|---|
| 进程内运行时 | `cordis-kernel` 的 Plugin、Context、Service 与 Event | 服务端启动入口与各运行插件 | Rust crate 版本和运行时兼容语义 |
| 业务 Rust | `agent-contracts` 中的 Turn、Store、调用上下文与业务 DTO | 应用编排、执行核心、能力插件 | Rust crate 版本和语义化版本 |
| HTTP | 请求、响应、错误、幂等和能力发现 | TUI、Web、Desktop、Welink、Pet、CLI | `/api/v1` 路径版本 |
| Event | Snapshot、持久事实和实时信号 | WebSocket、SSE、SDK | `event_type` 加 `event_version` |
| Worker RPC | 握手、调用、流、取消、健康、状态事务调用、迁移与恢复 | Plugin Manager、Worker Host | `codeagent.v1.*` 加握手协商 |
| Schema | JSON Schema、Manifest Schema、配置 Schema | 服务端、插件工具链和客户端 | 稳定 schema ID 加版本 |

网络 DTO 不直接复用内部 Rust 状态结构。所有跨边界消息都必须经过 DTO 或 Protobuf 转换层。

## 3. 标识与通用上下文

### 3.1 标识字段

| 字段 | 类型 | 约束 |
|---|---|---|
| `request_id` | string | 每个外部请求唯一，日志和错误必须返回 |
| `idempotency_key` | string | 写请求必填，按主体、资源和操作类型建立作用域 |
| `trace_id` | string | 关联请求、Turn、插件调用和执行器任务 |
| `session_id` | string | Session 范围资源必填 |
| `turn_id` | string | Turn 范围资源必填 |
| `plugin_id` | string | 插件调用必填 |
| `plugin_version` | string | 版本固定调用必填 |
| `event_id` | string | 每条事件唯一 |
| `sequence` | int64 | 仅持久事件使用，每个 Session 独立递增 |
| `stream_sequence` | int64 | 仅实时信号使用，每条连接独立递增 |
| `cursor` | string | 绑定 Session 的持久事件位置 |

### 3.2 CallContext

```rust
pub struct CallContext {
    pub request_id: RequestId,
    pub trace_id: TraceId,
    pub deadline: Instant,
    pub cancellation_token: CancellationToken,
    pub subject_id: SubjectId,
    pub workspace_id: Option<WorkspaceId>,
    pub session_id: Option<SessionId>,
    pub turn_id: Option<TurnId>,
    pub plugin_id: Option<PluginId>,
    pub plugin_version: Option<PluginVersion>,
    pub idempotency_key: Option<IdempotencyKey>,
}
```

查询调用不携带无关的 `turn_id`、`plugin_id` 或 `idempotency_key`。涉及副作用的调用必须携带幂等键和主体上下文。

## 4. Rust 公共 Trait

### 4.1 Plugin

`Plugin` 生命周期由 `cordis-kernel` 定义。服务端内建模块直接使用该接口，声明输入、准备和应用错误、Service 依赖及 apply 行为。`prepare` 只将配置准备为输入。运行时创建 Fiber，`apply` 通过 `ApplyContext` 发布 Service、注册 Event 和登记代次资源。运行时持有销毁责任。类型语义见 [插件运行时架构设计](plugin-runtime-architecture.md)。

下文 Capability Trait 表达业务调用边界。应用编排选择能力并固定 Turn 版本，执行核心只使用注入的接口。动态插件管理接口由 `PluginManagerService` 提供，Worker / WASI 调用继续使用宿主协议。

### 4.2 Capability Traits

```rust
pub trait ModelProvider: Send + Sync {
    async fn complete(
        &self,
        request: ModelRequest,
        ctx: CallContext,
    ) -> Result<ModelResult, StoreError>;

    async fn stream(
        &self,
        request: ModelRequest,
        ctx: CallContext,
    ) -> Result<ModelStream, StoreError>;
}

pub trait Tool: Send + Sync {
    fn descriptor(&self) -> ToolDescriptor;
    async fn invoke(
        &self,
        input: ToolInput,
        ctx: ToolContext,
    ) -> Result<ToolResult, StoreError>;
}

pub trait Policy: Send + Sync {
    async fn decide(&self, input: PolicyInput) -> Result<PolicyDecision, StoreError>;
}
```

Policy、生产持久化能力和核心 Kernel 在首版由可信内建 Rust 插件提供。动态插件只能提供 Manifest 允许的 Provider、Tool、Memory 和 Executor 能力。

以上公共 Trait 使用 Rust 原生 `async fn`。进程内异步类型擦除使用封装 Future。Worker 使用 Protobuf/gRPC，WASI 使用 Wasmtime 宿主适配协议。跨边界传输采用各自协议定义的数据。

### 4.3 Store Traits

当前 HTTP、SSE 和 WebSocket 的持久事件读取使用 `agent_contracts::VerifiedEventReader`。启动入口通过可信 `EventReadPlugin` 为服务端装配读取实现。读取器提供提交高水、持久位置检查和有界校验页面，保留内容引用、摘要、发生时间与恢复证据。传输层在线程池执行读操作。事件授权沿用服务端接入门禁。遇到隔离证据，由权威存储在独立写事务内复核同一 Session 的证据后再尝试隔离。

本机 Session 创建使用 `agent_contracts::SessionCreator`。应用经身份认证后选定 Session 标识，校验请求并持有应用协调锁，检查已删除标识。随后通过可信 `SessionCreateService` 执行 `SessionCreateCommand`。SQLite 实现在同一事务检查工作区归属、写入 Session 和初始分支，并保存完整请求的幂等回执。旧客户端只提供 Session 标识时使用默认工作区，并保留重复标识冲突。服务端仅在持久事务成功后更新应用状态。

分支创建使用 `SessionBranchWriter`。写事务先核对设备所属主体，再检查分支标识、父分支及切点是否匹配已有命令。重放原命令返回原结果。创建新分支需通过会话恢复闸门和切点验证，分支记录与 `BranchCreated` 事实同时提交。读取助手正文使用 `SessionMessageReader`，同一读视图核对主体、分支、Turn 和当前版本的完成事实引用。只读维护保留消息读取服务。两类操作都由服务端预先认证，服务退役后拒绝新请求。

归档与恢复共用 `SessionLifecycleStore`。应用识别设备主体后通过 `SessionLifecycleService` 提交命令。SQLite 事务内复核会话归属、预期版本、执行槽和幂等键，状态与领域事实一同提交。提交后由快照服务按现有触发条件读取。会话与快照 GET、游标恢复和订阅预检使用 `SessionProjectionReader`，同一读取视图核对主体并验证兼容快照。隔离时投影只提供状态和恢复信息。 HTTP 设备路由、原生 WebSocket 和浏览器票据共用其轻量资源可见性查询。每次授权读取后复核原服务代次。

HTTP 和 WebSocket 的 Turn 接纳共用 `TurnAdmissionStore`。应用协调队列并规划接替，存储在事务内重新核对 Session 归属、分支和幂等约束，再提交输入、Turn、能力版本绑定及接纳事实。`TurnLifecycleStore` 承接取消、恢复、完成及受支持的运行阶段转换，连同版本约束、控制回执、领域事实和后继执行槽一起提交。

`TurnContextReader` 为取得执行租约前的 TurnRunner 提供持久对话。可信 `TurnContextService` 在读操作前后检查插件代次。SQLite 在同一读事务中核对执行状态、预期版本、主体、Session 和工作区，再读取该 Turn 固定的有效 Profile，并从当前分支及切点之前的父分支取完整的已完成文本对。固定快照缺失或无法验证时拒绝执行。预算按 UTF-8 字节数加每条消息一字节计算。始终保留当前输入，由内核处理当前输入超限。读出后应用再次确认活动 Turn、状态版本与当前存储代次的健康门禁，再领取执行租约。

生产审批和检查点固定到同一 `RuntimeApprovalStore` 代次。等待提交、已批准检查点消费、拒绝或取消收束、过期暂停及续期使用业务命令。SQLite 仍在原事务内验证绑定、版本和审批时限，再提交事实与幂等回执。外部副作用在写入调用账本时再次核对已消费审批。

会话删除、导出和产物查询各自使用装配选定的可信服务。删除继续复核操作令牌、归属、版本与幂等，并先保存删除围栏证据。导出提交前按同一主体重算投影摘要，再记录回执。产物下载在读取受控文件之前和之后都核对相同发布证据。

副作用账本负责接纳意图、确认发布结果和按已验证证据结算。SQLite 接纳事务复验之前已消费的审批、活动 Turn 版本和固定包身份。已有意图只能查询结果。确认不可用时保留未知结果，等待后续对账。历史已撤销包的证据仅用于结算。

正常服务的通知收件箱由 `NotificationInbox` 提供给 HTTP 和桌面投递。确认事务复核主体、设备、事件与资源版本，并保存审计回执。只读诊断模式使用独立维护告警。

`SnapshotCapture` 承接阈值、备份、人工维护及停机快照的捕获。应用传递触发原因和标识，存储在一致事务视图内生成快照并处理待办。应用先排空业务写入再执行停机快照，最终 WAL 归档覆盖该次写入。

下列 `SessionStore`、`TaskStateStore` 和 `EventStore` 签名保留为目标契约草案。当前的生产入口以各自的类型化命令和查询为准。完整替换数据库前还需要覆盖设备凭据、调用时版本复验、恢复、备份与其它文件运维边界。

| 契约 | 需要明确的事务边界 |
|---|---|
| `SessionStore` | 创建使用 `SessionCreator`，分支创建使用 `SessionBranchWriter`，已发布的助手正文使用 `SessionMessageReader`。消息写入随接纳或完成事务提交。快照读取结果包含授权范围、Schema 与恢复状态 |
| `TaskStateStore` | 接纳使用 `TurnAdmissionStore`，普通状态转换使用 `TurnLifecycleStore`。运行检查点、审批与调用账本由独立事务处理。恢复查询包含 Schema 和待协调元数据 |
| `EventStore` | 投影读取使用既有 `VerifiedEventReader`。领域事实与对应业务命令原子追加。快照捕获使用 `SnapshotCapture`，快照投影使用 `SessionProjectionReader`，恢复写入仍由当前存储实现提供 |

```rust
pub trait SessionStore: Send + Sync {
    async fn create(&self, input: CreateSession) -> StoreResult<SessionRecord>;
    async fn append_message(
        &self,
        session_id: SessionId,
        message: Message,
    ) -> StoreResult<Version>;
    async fn get_snapshot(&self, session_id: SessionId) -> StoreResult<SessionSnapshot>;
}

pub trait TaskStateStore: Send + Sync {
    async fn admit_turn(&self, input: SubmitTurn) -> StoreResult<TurnRecord>;
    async fn commit_transition(&self, transition: TurnTransition) -> StoreResult<Version>;
    async fn list_recoverable(&self) -> StoreResult<Vec<RecoverableTurn>>;
}

pub trait EventStore: Send + Sync {
    async fn append(&self, event: DurableEvent) -> StoreResult<EventPosition>;
    async fn read_from(&self, cursor: Cursor) -> StoreResult<EventBatch>;
    async fn save_snapshot(&self, snapshot: SessionSnapshot) -> StoreResult<SnapshotId>;
}
```

## 5. DTO 与错误

### 5.1 Session 与 Turn DTO

| DTO | 必填字段 | 关键约束 |
|---|---|---|
| `CreateSession` | `request_id`、`idempotency_key`、`workspace_id`、`title`、`config_profile` | 工作区必须属于当前主体 |
| `SubmitTurn` | `request_id`、`idempotency_key`、`session_id`、`input`、`client_capabilities` | Session 必须可接纳，队列达到 8 时返回 `queue_full` |
| `CancelTurn` | `request_id`、`idempotency_key`、`turn_id`、`reason`、`state_version` | 版本不匹配返回 `conflict` |
| `ApprovalDecision` | `request_id`、`idempotency_key`、`approval_id`、`decision`、`turn_state_version` | 只能响应当前主体绑定且未过期的审批 |
| `ResumeTurn` | `request_id`、`idempotency_key`、`turn_id`、`state_version` | 重新检查 Policy、插件版本、预算和审批 |

### 5.2 ErrorObject

```json
{
  "type": "https://codeagent/errors/conflict",
  "title": "Resource version conflict",
  "status": 409,
  "code": "conflict",
  "detail": "The Turn version is stale",
  "instance": "/api/v1/turns/turn-123",
  "request_id": "req-123",
  "retryable": true,
  "retry_after": 0,
  "details": {
    "expected_version": 7,
    "actual_version": 8
  }
}
```

事件订阅或分页因游标失效返回 `400 validation` 或 `409 conflict` 时，响应可附带成对的 `snapshot` 和 `cursor`。两字段使用当前凭据授权的 Session 投影。`cursor` 与 `snapshot.last_sequence` 对应，客户端可用它替换本地基线。未授权和会话隔离错误仅返回原错误。WebSocket 订阅错误沿用原控制帧，超出回执上限时省略这对扩展字段，客户端可独立读取快照。 [ErrorObject](../commons/contracts/schemas/codeagent/v1/common/ErrorObject.schema.json)

稳定错误码如下。

| code | HTTP | 默认处理 |
|---|---:|---|
| `validation` | 400 | 修正字段后重试 |
| `not_found` | 404 | 返回资源不存在 |
| `permission_denied` | 403 | 不自动重试 |
| `approval_required` | 202 | 等待审批 |
| `conflict` | 409 | 重新读取版本后重试 |
| `session_recovery_required` | 409 | 暂停该 Session 的回放和写入，读取恢复状态并等待复验 |
| `queue_full` | 429 | 等待队列容量释放 |
| `rate_limited` | 429 | 使用 `retry_after` 重试 |
| `resource_exhausted` | 429 | 终止当前操作或进入维护 |
| `unavailable` | 503 | 退避重试或暂停 |
| `timeout` | 504 | 检查调用账本后重试 |
| `version_incompatible` | 409 | 升级或回滚版本 |
| `state_migration_failed` | 503 | 回滚并进入维护 |
| `side_effect_unknown` | 409 | 对账，不直接重放 |
| `cancelled` | 499 | 记录取消事实 |
| `internal` | 500 | 记录 Trace 并返回新 request_id |

## 6. HTTP API

### 6.1 Endpoint

| 方法 | 路径 | 请求体 | 成功响应 |
|---|---|---|---|
| POST | `/api/v1/sessions` | `CreateSession` | `201 SessionView` |
| GET | `/api/v1/sessions` | 可选 `limit` 与 `after` | `200 SessionCatalogPage` |
| GET | `/api/v1/sessions/{session_id}` | 无 | `200 SessionSnapshot` |
| POST | `/api/v1/sessions/{session_id}/archive` | `SessionLifecycleCommand` | `200 SessionLifecycleReceipt` |
| POST | `/api/v1/sessions/{session_id}/restore` | `SessionLifecycleCommand` | `200 SessionLifecycleReceipt` |
| POST | `/api/v1/sessions/{session_id}/branches` | `CreateBranch` | `201 BranchReceipt` |
| POST | `/api/v1/sessions/{session_id}/turns` | `SubmitTurn` | `202 TurnHandle` |
| POST | `/api/v1/turns/{turn_id}/cancel` | `CancelTurn` | `202 CancelOutcome` |
| POST | `/api/v1/turns/{turn_id}/resume` | `ResumeTurn` | `202 TurnHandle` |
| GET | `/api/v1/sessions/{session_id}/approval` | 无 | `200 PendingRuntimeApproval` 或 `null` |
| POST | `/api/v1/approvals/{approval_id}/respond` | `ApprovalDecision` | `202 ApprovalOutcome` |
| POST | `/api/v1/approvals/{approval_id}/renew` | `ApprovalRenewal` | `202 ApprovalRenewalReceipt` |
| GET | `/api/v1/approvals/renewal-candidates?after={turn_id}` | 无 | `200 ApprovalRenewalPage` |
| GET | `/api/v1/sessions/{session_id}/events` | query `cursor` | `200 EventBatch` |
| GET | `/api/v1/sessions/{session_id}/backup` | 无 | `200 SessionBackupStatus` |
| GET | `/api/v1/sessions/{session_id}/snapshot` | 无 | `200 SessionSnapshot` |
| GET | `/api/v1/sessions/{session_id}/messages/{message_id}` | 无 | `200 MessageOutput` |
| GET | `/api/v1/capabilities` | 无 | `200 CapabilityDocument` |
| GET | `/api/v1/status` | 无 | `200 ServiceStatus` |
| POST | `/api/v1/status/health-check` | `{}` | `200 ManualHealthReport` |
| GET | `/api/v1/admin/maintenance` | 无 | `200 OperatorMaintenanceState` |
| POST | `/api/v1/admin/maintenance/enter` | `OperatorMaintenanceCommand` | 预览 `202 OperatorMaintenanceConfirmation`，确认 `200 OperatorMaintenanceState` |
| POST | `/api/v1/admin/maintenance/exit` | `OperatorMaintenanceCommand` | 预览 `202 OperatorMaintenanceConfirmation`，确认 `200 OperatorMaintenanceState` |
| POST | `/api/v1/auth/logout` | `{}` | `204`，撤销当前短期令牌 |
| POST | `/api/v1/auth/devices/{device_id}/revoke` | `{"confirm":true}` | `204`，撤销目标设备及其短期凭据 |
| GET | `/api/v1/notifications` | 可选 `limit` 与 `after` | `200 NotificationPage` |
| POST | `/api/v1/notifications/{notification_id}/acknowledge` | `NotificationAcknowledgement` | `200 NotificationAckReceipt` |
| GET | `/api/v1/admin/profile` | 无 | `200 ProfileStatus` |
| POST | `/api/v1/admin/profile/update` | `ProfileChange`，必须带 YAML 补丁 | `202 ProfileChangeReceipt` |
| POST | `/api/v1/admin/profile/rollback` | `ProfileChange`，省略 YAML 补丁 | `202 ProfileChangeReceipt` |
| GET | `/api/v1/admin/model-credential` | 无 | `200 ModelCredentialStatus` |
| POST | `/api/v1/admin/model-credential/rotate` | `ModelCredentialRotate` | `202 ModelCredentialReceipt` |
| POST | `/api/v1/status/stop` | `{"confirm":true}` | `202`，无正文 |
| GET | `/api/v1/sessions/{session_id}/backup` | 无 | `200` 返回全量备份完成时间、可恢复游标和当前事件游标 |
| GET | `/api/v1/plugins` | 无 | `200 PluginList` |
| GET | `/api/v1/plugins/{plugin_id}/runtime` | 无 | `200 PluginRuntime` |
| POST | `/api/v1/plugins/{plugin_id}/upgrade` | `PluginChange` | `202 PluginChangeReceipt` |
| POST | `/api/v1/plugins/{plugin_id}/rollback` | `PluginChange` | `202 PluginChangeReceipt` |
| POST | `/api/v1/plugins/{plugin_id}/disable` | `PluginChange` | `202 PluginChangeReceipt` |
| POST | `/api/v1/plugins/{plugin_id}/emergency-revoke` | `PluginEmergencyRevocation` | `200 PluginEmergencyRevocationReceipt` |
| POST | `/api/v1/backups` | `CreateBackup` | `202 BackupReport` |
| GET | `/api/v1/recovery` | 无 | `200 RecoveryStatus` |
| GET | `/api/v1/recovery/report` | 无 | `200 RecoveryReport`，限可信原生启动器 |
| POST | `/api/v1/diagnostics/export` | `DiagnosticsExportCommand` | `202 DiagnosticsExportReceipt` |
| GET | `/api/v1/diagnostics/exports/{export_id}` | 无 | `200 application/zip` |
| POST | `/api/v1/sessions/{session_id}/export` | `ExportRequest` | `202 ExportHandle` |
| GET | `/api/v1/sessions/{session_id}/exports/{export_id}` | 无 | `200 application/zip` |
| POST | `/api/v1/sessions/{session_id}/delete` | `DeleteSession` | `202 DeleteReport` |

`ServiceStatus.can_stop` 表示当前凭据是否可请求本机排空。实际停机请求需使用可信启动器令牌，须显式确认，正常状态和诊断维护状态均可处理。`202` 表示服务已接收停机请求，排空结果以本机状态文件为准。

紧急撤销只接受本机原生连接。手动启动使用可信启动器令牌，托管服务在系统凭据库按监听地址发布专用紧急撤销令牌。托管令牌仅授权 `POST /api/v1/plugins/{plugin_id}/emergency-revoke`。服务只在当前实例内存保留令牌摘要，按单调时钟及 UTC 共同校验 5 分钟期限，每 4 分钟轮换。它可以在主库故障或启动只读维护时验证，服务重启后旧摘要失效。浏览器来源、Fetch Metadata、Cookie 和 CSRF 请求头触发拒绝。普通设备、托管插件管理、Profile 管理和维护告警凭据均无此权限。

紧急撤销请求须提交 `confirm: true`、精确版本、64 位小写十六进制 ZIP SHA-256 和撤销原因。插件 ID 与版本分别限 128 UTF-8 字节，原因限 256 UTF-8 字节，JSON 请求体上限 2048 字节。完整确认正文解析后，服务在接纳写入前再次验证托管凭据。若上传期间凭据已过期或被轮换淘汰，返回 `401`，未接纳的命令不会写入撤销证据。

紧急撤销返回 `503` 时，可在 Problem Details 的 `details.revocation_state` 识别已观察到的进度。值 `visible_sync_unconfirmed` 表示运行时已观察到撤销证据并阻断派发，磁盘证据或持久同步仍待确认。值 `recorded_pending_confirmation` 表示独立撤销已持久化，收束或主库投影待确认。无此字段时没有可报告的撤销证据。两种状态都可用原命令复验，不重新派发未确认的调用。

`200` 确认独立撤销证据持久化、精确匹配的运行时收束和主库审计投影。回执只含插件 ID、版本、包摘要、UTC Unix 秒时间及 `status: revoked`。请求数据不合法时返回 `400`，身份未验证时返回 `401`，权限不足时返回 `403`，包身份与已有命令冲突时返回 `409`。正文超限返回 `413`，缺少 JSON 内容类型返回 `415`。任何撤销步骤未确认时返回 `503`，独立账本可能已记录撤销。重试需提交相同插件身份、版本、摘要和原因。 [PluginEmergencyRevocation](../commons/contracts/schemas/codeagent/v1/client/PluginEmergencyRevocation.schema.json) · [PluginEmergencyRevocationReceipt](../commons/contracts/schemas/codeagent/v1/client/PluginEmergencyRevocationReceipt.schema.json)

`ServiceStatus.can_logout` 仅在可写服务确认普通设备或浏览器令牌可主动撤销时返回。注销没有目标字段。浏览器注销使用同源 Origin 和 CSRF proof。原生可信启动器的设备撤销仅作用于当前本机用户，且重复确认不会重复生成审计。注销和设备撤销是幂等状态转换，注销重试若收到 `401`，该令牌已无权继续访问。

`ServiceStatus` 的响应结构由 `commons/contracts/schemas/codeagent/v1/client/ServiceStatus.schema.json` 定义。可选的 `backup_retention_days` 是当前自动备份的正常保留期。可选的 `last_backup_recovery` 包含最近一次实际从备份进入只读维护的耗时和完成时间。各消费端对旧版本服务或缺少有效历史的响应保持兼容。

运行中确认主库故障时，`status` 变为 `maintenance`，并返回可选 `storage_fault`。故障值为 `corrupt`、`disk_full` 或 `critical_schema_missing`。新的业务写命令返回 `503`，且 `retryable: false`。可信启动器仍可请求停机，可信启动器或托管紧急撤销凭据可向独立插件账本提交紧急撤销。

人工维护接口只接纳原生可信启动器。预览提交 `request_id`、`idempotency_key` 和 `expected_revision`。确认在同一动作上复用这些字段，并携带 60 秒内有效的 `confirmation_token`。普通设备、浏览器和维护告警凭据均没有切换权限。成功状态包含 `phase` 和 `revision`，首次启动为 `ready` 且修订为 0。进入先提交 `draining`，排空完成并保存维护快照后以同一修订返回 `maintenance`。退出经健康核对后提交下一修订 `ready`。已完成的原命令可重放其回执，已被新修订接管的未完成命令、旧预览修订或复用请求标识的异内容命令返回 `409`。恢复维护与主库故障由独立保护控制。

服务公布 `manual_health_check` 时，带写权限的本机凭据可主动检查已登记组件。浏览器提交使用原有的同源和 CSRF 规则。命令只接受空 JSON 对象，客户端不提供地址、命令或插件标识。同一服务可执行一项检查，重入返回 `429`，维护或停机门禁拒绝执行。报告禁止缓存，每个组件独立反映状态，部分组件超时仍返回 `200`。检查并行使用 Profile 的 `health_probe_deadline_seconds`，上限 10 秒。

`ManualHealthReport` 包含 `process`、`cordis`、`sqlite`、`external_dependencies`、`plugins` 和 `plugins_truncated`。状态取值为 `healthy`、`degraded`、`unavailable`、`timed_out`、`not_selected` 或 `not_checked`。插件列表最多 32 项，条目包含唯一的 `plugin_id`、可空的 `version`、`source` 和 `status`。`source` 取 `probe` 或 `observation`。旧字段 `external_dependencies` 继续固定为 `not_checked`。可选 `model_dependency` 取 `healthy`、`unavailable` 或 `timed_out`，只有装配了本机模型的写服务才返回。模型探测使用固定合成输入和当前凭据，无会话内容及工具，最多请求一个输出 Token。 [ManualHealthReport](../commons/contracts/schemas/codeagent/v1/client/ManualHealthReport.schema.json)

原生 Worker 的运行时查询可返回 `worker_health.resources`，手动检查可在对应插件条目返回同结构的 `resources`。宿主基于精确 Worker 实例的进程和受控暂存工件采样。`cpu_millis` 为进程累计 CPU 毫秒，`resident_memory_bytes` 为采样时的常驻内存字节数，`disk_used_bytes` 为同一实例暂存工件的逻辑文件长度，`active_calls` 为宿主持有的实际调用租约数。无法取证的项目省略，无项目可用时省略整个对象。

被动查询仅在当前精确实例就绪时投影资源，不发送探测，原业务健康窗口照常返回。手动检查的探测结果独立于宿主采样，插件报告不可用或探测超时时，仍可返回已就绪实例的宿主读数。连接断开、实例不再就绪或插件未选用时省略资源。独立 Health 探测不计入业务在途调用，来宾自报的资源数值不进入宿主投影。 [PluginRuntime](../commons/contracts/schemas/codeagent/v1/client/PluginRuntime.schema.json)

同一原生 Worker 实例可在 `worker_health.last_fault` 及手动检查对应插件的 `last_fault` 返回最近一条结构化故障。条目包含宿主分类的 `code`、`origin` 和 UTC Unix 秒 `observed_at_unix_seconds`。来宾来源只表示协议关联校验通过的失败终态或已知健康状态，取值为 `invocation_failed`、`health_degraded` 或 `health_unavailable`。宿主来源表示宿主观测，取值为 `invalid_reply`、`invocation_timeout`、`health_timeout`、`transport_unavailable` 或 `host_adapter_failed`。响应只包含上述固定字段，来宾消息、错误正文、标识和自报时间均不公开。

故障记录只在当前服务内存保留，成功调用不会清除最近故障。选版仍指向同一完整签名包而实例已退出时可以保留该条观测。新实例不继承旧实例故障，未选用或从未观测到故障时省略该字段。手动探测可以更新最近故障，仍不改变业务健康窗口或熔断状态。

就绪的原生 Worker 可在 `worker_health.dependencies` 和手动报告对应插件的 `dependencies` 返回宿主已确认的装配结果。对象包含 `state`、已绑定服务数 `bound_services` 和缺失可选服务数 `missing_optional_services`。`satisfied` 表示没有缺失的可选服务，`degraded` 表示至少缺失一项可选服务。宿主从精确签名选版的装配计划取得计数，省略未装配或不再就绪的实例，响应中不返回清单原始值。

Web 在同一协议主版本中忽略 `last_fault` 和 `dependencies` 内未识别的可选字段，继续校验已定义的必填字段、分类、时间和计数关系。状态面板与插件详情只显示上述固定分类、时间和计数。

缺少可选依赖的就绪 Worker 在手动报告中从 `healthy` 降为 `degraded`，已有不可用或探测超时状态保持原样。依赖装配结果不会改变业务窗口、熔断器或连接状态。手动报告的 `external_dependencies` 仍为 `not_checked`。

托管服务的 `ServiceStatus.desktop_notification_delivery` 可包含最近一次桌面投递的 `state` 和 UTC Unix 秒 `occurred_at`。`state` 为 `submitting`、`submitted`、`unavailable`、`interrupted` 或 `failed`。无记录或服务未启用系统投递时省略该字段。`submitted` 表示已提交给操作系统，确认情况仍以通知收件箱的回执为准。

会话列表返回当前主体的活动、空闲、已归档、待恢复及恢复中会话摘要。按会话标识升序分页，默认 50 条，范围为 1 至 100。使用返回的 `next_after` 作为下一页的 `after`，值为 `null` 时结束。旧会话的标题可以为空。会话的 `retention_until` 采用 RFC 3339 UTC 格式，与列表其余字段在同一次查询中取得。缺少可解析的历史值时省略该字段。 [SessionCatalogPage](../commons/contracts/schemas/codeagent/v1/client/SessionCatalogPage.schema.json)

通知收件箱按标识升序分页，默认 50 条，范围为 1 至 100。`NotificationPage` 包含 `notifications` 和可以为 `null` 的 `next_after`。通知包含 `notification_id`、`event_id`、可空的 `session_id` 和 `turn_id`、`category`、`state`、`occurred_at`、`resource_version`、`severity`、`title` 和 `suggested_action`。列表只返回当前主体待确认且仍适用的通知。同一次翻页过程中新增的通知可通过重新读取首页获取。

`NotificationAcknowledgement` 包含 `event_id`、`resource_version`、`request_id` 和 `idempotency_key`。服务端从凭据取得主体和设备，在同一事务中核对通知归属与当前版本，提交确认和审计。`NotificationAckReceipt` 返回 `notification_id`、`event_id`、`resource_version`、`acknowledged_at` 和状态 `acknowledged`。同一主体对同一通知及版本重复确认时返回原回执。通知不存在或不属于当前主体返回 `404`，通知已过期、版本或事件不符、首次写入的幂等键已被其他通知使用时返回 `409`。通知列表和确认响应均禁止缓存。确认只更新通知账本，会话中的确认事实可通知其他消费端刷新视图。

只读维护期间，收件箱只发布当前 `maintenance` 告警。相同确认接口只接受当前告警的标识和版本，由回环监听验证可信原生启动器凭据或按监听地址发布的专用维护凭据。带浏览器来源或 Fetch Metadata 的请求不能使用专用维护凭据。恢复库中的历史设备凭据不能通过认证。确认与原回执保存在独立本机文件，同一次维护重启可重放回执。历史业务写操作继续受维护门禁保护。

托管服务的维护凭据在 OS Keychain 的独立槽中生效 5 分钟，每 4 分钟轮换。服务器只保存限时令牌摘要，重启后旧摘要失效。维护凭据只许可 `GET /api/v1/status`、`GET /api/v1/notifications` 和精确匹配当前维护告警的确认路径。客户端使用专用 `MaintenanceClient` 时直接调用这些接口。

诊断包命令和回执分别由 [DiagnosticsExportCommand](../commons/contracts/schemas/codeagent/v1/client/DiagnosticsExportCommand.schema.json) 和 [DiagnosticsExportReceipt](../commons/contracts/schemas/codeagent/v1/client/DiagnosticsExportReceipt.schema.json) 约束。正常服务接受可信启动器或具备对应操作权限的本机设备。浏览器 POST 执行同源和 CSRF 校验。确认令牌及下载句柄绑定到原操作者。客户端下载时校验回执中的相对路径与 `export_id` 相符，再核对 ZIP 长度与实际 SHA-256。

会话快照的 `retention_until_unix_seconds` 是可选的只读 UTC 截止时间，与 Session 主记录和快照在同一读事务取得。旧版服务和无法解析的历史日期可省略。快照读取不改变到期时间，客户端保持续订游标语义。 [SessionSnapshot](../commons/contracts/schemas/codeagent/v1/client/SessionSnapshot.schema.json)

隔离 Session 的快照和目录投影使用 `RecoveryError` 或 `Recovering`。快照可包含 `recovery`，字段为 `state`、`revision`、`issue_code` 和可空的 `sequence`。恢复完成后 `recovery.state` 为 `Active`，顶层状态回到原生命周期。冻结期间快照省略分支目录和已保存快照内容。回放分页、建立订阅和新 Turn 接纳返回 `409 session_recovery_required`。已建立的订阅遇到验证失败时关闭。消费端可重新读取快照显示恢复状态。 [SessionSnapshot](../commons/contracts/schemas/codeagent/v1/client/SessionSnapshot.schema.json)

Profile 管理限于原生回环客户端，凭据使用可信启动器或托管服务的独立 Profile 管理槽。命令包含 `request_id`、`idempotency_key` 和 `expected_revision`。更新在 `yaml` 中提交最多 64 KiB 的补丁，回滚禁止附带补丁。确认时以相同命令附带 `confirmation_token`，其摘要与操作者、修订和命令一起绑定持久回执。确认前返回变更字段清单。发布后返回已提交的 `revision` 和 `snapshot_id`。回滚以新的修订指向上一份完整快照，仍须通过当前安全约束。

服务启动时，候选 Profile 先进入私有装配。运行部件、启动凭据和恢复校验就绪后，初始修订或重启换版与 Turn 恢复、队首领取在同一个 SQLite 事务中提交。事务失败时保留此前的有效修订，队列也不会生成对应的 `TurnStarted`。提交后才重建共享协调器并执行可能推进后继 Turn 的副作用对账，最后发布就绪状态。若启动进入只读维护，后续启动继续以此前已接受的安全设置为基准。

### 回环模型密钥轮换

原生客户通过 `GET /api/v1/admin/model-credential` 查询 `active_version`。有版本时返回不透明标识，尚未轮换时返回 `null`。`POST /api/v1/admin/model-credential/rotate` 首次提交 `request_id`、`idempotency_key`、`expected_version` 及 `credential`，候选通过回环健康检查后返回 `confirmation_required` 和 60 秒内有效的 `confirmation_token`。确认时复用请求标识和期望版本，以票据替换凭据字段。首次确认还要复核预览绑定的 Provider 代次仍然活跃。成功返回 `applied` 和 `version`，相同确认可在该代次退役后重放原回执。状态和确认响应标有 `Cache-Control: no-store`。浏览器、普通设备及 Worker 无法使用此管理入口。

首次轮换须显式传入 `expected_version: null`。查询及回执中的版本均为不透明标识，只有预览请求携带候选密钥。 [密钥查询 Schema](../commons/contracts/schemas/codeagent/v1/client/ModelCredentialStatus.schema.json) · [轮换请求 Schema](../commons/contracts/schemas/codeagent/v1/client/ModelCredentialRotate.schema.json) · [轮换回执 Schema](../commons/contracts/schemas/codeagent/v1/client/ModelCredentialReceipt.schema.json)

Profile 状态与变更分别发布版本化 Schema。预览回执包含确认票据、过期时间和字段路径，持久化完成回执包含修订号与快照标识。 [Profile 状态 Schema](../commons/contracts/schemas/codeagent/v1/client/ProfileStatus.schema.json) · [变更请求 Schema](../commons/contracts/schemas/codeagent/v1/client/ProfileChange.schema.json) · [变更回执 Schema](../commons/contracts/schemas/codeagent/v1/client/ProfileChangeReceipt.schema.json)

在线插件管理先读取目标插件的持久活动版本、上一版本和 `revision`。首次 POST 提交 `request_id`、`idempotency_key`、`expected_revision`、`target_version` 和完整签名包的 `package_sha256`。升级指向已经安装的签名包，回滚绑定上一版本，停用绑定活动版本。服务返回 60 秒有效的 `confirmation_token`，由操作者确认后随原命令提交。同一操作的命令、版本、包摘要和确认均绑定启动器身份或实际设备。浏览器写请求沿用 Origin 和 CSRF 校验。专用托管插件凭据只可在无 Origin 的本机管理路由使用。

永久签名撤销由离线本机命令执行。`GET /api/v1/plugins` 的 `rejected` 可含 `kind: revoked` 条目。其 `revocation` 对象包含 `plugin_id`、`version`、`package_sha256` 和 `revoked_at_unix_seconds`，撤销原因和本地路径留在本机审计域。

`confirmation_required` 回执携带原 `revision`。`applied` 回执携带后继 `revision` 及切换时的活动版本、上一版本和包摘要。确认后先提交持久审计，再尝试切流。精确重放返回已提交的终态，修订或身份冲突返回 `409`。候选启动失败且已确认未切流时，返回不可重试的 `503`，新的尝试使用新命令。发布结果未知时保留原意图，等待使用持久选择证据对账。已验证失败的回执不会再次启动候选。

`PluginRuntime` 的授权只读 GET 可包含原生 `worker_health`。`managed` 表示是否支持在线变更，`connection` 为 `ready`、`unavailable` 或 `not_selected`。固定 Worker 的 `managed` 为 `false`，版本和完整包摘要来自可信启动绑定，`revision` 为 0，上一选版为空。宿主具有可用调用窗口时返回 `window`，包括 `state`、`breaker`、`window_seconds`、`samples`、`error_rate_basis_points`、`p95_latency_ms` 和可空的 `baseline_latency_ms`。100 个基点等于 1%。`breaker` 可为 `closed`、`open` 或 `half_open`。该快照不写入审计或变更回执，读取不会触发探测或开启写权限，无 Worker 观测的运行时省略该字段。

已配置的 WASI Component 返回可选 `wasi_health`，包含 `managed`、`state` 和可空的 `exhausted_resource`。`ready` 表示已装载且当前包没有资源封存记录。`unhealthy` 表示宿主已封存当前完整签名包，并返回首个超限资源 `fuel`、`memory`、`table`、`message_bytes` 或 `deadline`。`not_selected` 表示无活动版本。`unavailable` 表示有活动选版，暂无可观测实例。固定 WASI 的 `managed` 为 `false`、`revision` 为 0，上一选版为空。每份响应至多包含一种运行时健康观测。

Session 导出要求本机连接、写权限及会话归属。浏览器写请求执行同源和 CSRF 校验。首次 POST 提交 `request_id`、`idempotency_key` 和当前 `state_version`，返回 `confirmation_required`、`session_id`、版本、60 秒有效的 `confirmation_token` 和 `expires_at_unix_seconds`。用户确认后，以相同标识和版本携带令牌再次 POST。发布返回 `ready`、`session_id`、版本、`export_id`、`download_path`、`size_bytes` 和有效期。相同确认请求在下载有效期内重放原句柄。会话版本、待导出投影、令牌或附件校验冲突返回 `409`。已完成的命令保留审计期内的幂等键。下载使用同一归属主体的读权限，句柄有效期为 60 秒。会话删除、服务重启或句柄失效后返回 `404`。确认、回执和 ZIP 响应禁止缓存，保存位置由客户端控制。

本机可写服务通过能力集合中的 `session_artifacts` 公布单产物读取。授权主体通过 `GET /api/v1/sessions/{session_id}/artifacts?after={artifact_id}` 获取 [SessionArtifactPage](../commons/contracts/schemas/codeagent/v1/client/SessionArtifactPage.schema.json)。首屏省略 `after`，后续将 `next_after` 原样传入。每页最多 50 项，按产物标识升序排列。条目仅含产物标识与内容摘要，且均为 64 位小写十六进制字符串。服务在读事务内核对归属、审批和发布证据。

`GET /api/v1/sessions/{session_id}/artifacts/{artifact_id}` 对同一会话及主体检查发布证据，经受控文件访问验证 SHA-256 后完整返回最多 16 KiB 的 UTF-8 文本，并再次核对发布证据。认证失败返回 `401`。会话或产物不在当前主体可读范围内，以及产物尚未发布时返回 `404`。无效标识返回 `400`，证据或文件校验冲突返回 `409`。正文响应为 `text/plain; charset=utf-8`，使用 `attachment; filename="{artifact_id}.txt"` 和 `X-Content-Type-Options: nosniff`。目录与正文禁止缓存。浏览器将正文作为文本预览。

Session 删除使用同一路径发起两次请求。首次提交 `request_id`、`idempotency_key` 和当前 `state_version`，返回 `confirmation_required`、`confirmation_token` 和 `expires_at_unix_seconds`。用户明确确认后提交相同字段和令牌。成功返回 `Deleted` 和新版本，精确重试得到原回执。两种响应均使用 `Cache-Control: no-store`。版本、内容、活动任务或托管文件边界冲突时返回 `409 conflict`。

可写服务由 `SessionDeletionService` 发布可信 `SessionDeletionStore`。HTTP 层认证主体并生成短期随机令牌，存储接收摘要。确认时先在应用锁外核验产物并准备一次性提交，再在应用锁内复核服务代次并调用提交。SQLite 原子校验主体、版本、删除视图及令牌，保存业务回执和审计，并在主库提交前写入与备份恢复共享的删除护栏。应用状态只在持久提交成功后移除 Session。

所有写操作都必须经过认证、主体权限、Policy、幂等和资源版本校验。插件升级、回滚、停用、备份、导出和删除还必须执行二次确认，并写入审计。关键插件停用必须先进入维护流程。

手动全量备份由具备本机管理凭据的启动器调用。首次 POST 提交 `request_id` 和 `idempotency_key`，收到 `confirmation_required` 及有效期为 60 秒的 `confirmation_token`。用户确认后，以相同标识附带该令牌再次提交。服务先写入确认审计，再生成并验证镜像，随后追加带镜像摘要的发布审计。成功回执包含 `completed` 状态、`backup_id`、完成时间、字节数及 SHA-256。已确认命令可以凭原令牌幂等重试；已发布镜像丢失后重试返回 `409`。每日任务与手动命令共用备份执行槽，繁忙时返回可重试的 `503`。

`ServiceStatus.can_create_backup` 表示正常运行且备份已启用的服务是否接受当前凭据的手动备份请求。缺失或为 `false` 时，状态面板隐藏入口。客户端只提交原确认所属的连接和命令，并核对 `backup_id` 等于 `manual-` 加原幂等键的 SHA-256 小写十六进制字符串。回执和界面不包含服务端保存路径。

消费者使用 `TurnCompleted.output_message_id` 或快照的助手消息标识查询正文。`MessageOutput` 返回 `session_id`、`turn_id`、`message_id` 和纯文本 `text`，使用与会话快照相同的认证，响应禁止缓存。服务只返回该会话内已由完成事实发布的助手正文。其他会话、未发布及不存在的标识统一返回 `404`。

会话归档与恢复使用 `request_id`、`idempotency_key` 和当前 Session 的 `state_version`。没有活动或未结束 Turn 的 Active、Idle 会话可归档，Archived 可恢复到 Active。回执包含 `session_id`、`state` 及新版本。相同命令重试重放原回执，复用幂等键提交不同命令或使用过期版本返回 `409`。归档期间仍可查询，状态恢复前禁止新建分支和接纳或恢复 Turn。

Session 创建、分支创建、归档和恢复在 SQLite 写锁等待超限时返回 `409 conflict`，且 `retryable` 为 `true`。客户端可在锁释放后重试原请求。分支使用原 `branch_id`、父分支和切点，归档和恢复同时保留原 `request_id`、`idempotency_key` 和 `state_version`。分支标识冲突、状态或版本不符及幂等命令不一致时，`retryable` 为 `false`。

### 6.2 认证

首版只允许回环 HTTP、WebSocket 和 SSE。CLI 或桌面启动器使用 OS Keychain 中的设备凭据申请短期令牌。浏览器通过一次性引导 nonce 换取令牌。令牌不进入 URL，服务端只保存令牌哈希。

浏览器使用设备令牌的读权限和有效 CSRF proof 向 `POST /api/v1/sessions/{session_id}/events/ws-ticket` 提交空对象。服务核对 Host、Origin 与会话归属，返回禁止缓存的 [BrowserWebSocketTicket](../commons/contracts/schemas/codeagent/v1/client/BrowserWebSocketTicket.schema.json)。票据有效期为 10 秒，每个服务实例最多保留 128 张待兑换票据。服务内只保存票据摘要、原令牌摘要和会话绑定。

浏览器向 `GET /api/v1/sessions/{session_id}/events/browser-ws?cursor={cursor}` 提供 `codeagent.v1` 和 `ticket.<ticket>` 两个子协议，服务只回显 `codeagent.v1`。握手原子消费当前会话的票据并复验原设备令牌，连接继续按撤销、过期和会话归属复验。服务使用与 SSE 相同的事件 Envelope。浏览器接口只传事件，收到文本控制帧即关闭。重新连接需要新票据，并沿用快照与持久游标的续订规则。

## 7. Event Envelope

### 7.1 Durable Event

```json
{
  "event_id": "evt-100",
  "event_type": "turn.completed",
  "event_version": 1,
  "durability": "durable",
  "session_id": "session-1",
  "turn_id": "turn-1",
  "sequence": 100,
  "cursor": "session-1:100",
  "occurred_at": "2026-11-22T10:00:00Z",
  "payload": {}
}
```

### 7.2 Transient Signal

```json
{
  "event_id": "evt-live-101",
  "event_type": "turn.progress",
  "event_version": 1,
  "durability": "transient",
  "session_id": "session-1",
  "turn_id": "turn-1",
  "stream_sequence": 101,
  "occurred_at": "2026-11-22T10:00:01Z",
  "payload": {}
}
```

持久事件只按 Session 递增。实时信号可以合并或丢弃，断线后不保证补发。客户端重连必须先获取 Session 快照，再使用持久 cursor 补齐事实。

服务端为已授权的 Turn 发送 `Token` 和 `ToolProgress`。`Token.payload.text` 仅含模型回复的纯文本增量，单帧最多 4 KiB。`turn_state_version` 固定本次运行尝试，`token_index` 从 1 开始按本次尝试的纯文本片段递增，客户端可以识别中途加入或丢帧导致的草稿缺口。`ToolProgress.payload` 含固定的 `operation` 和 `phase`，进度可为 `started`、`completed`、`approval_required`、`denied` 或 `failed`。工具参数、结果正文和审批标识不会进入进度信号。实时缓冲保留最多 128 帧，慢连接可以丢弃旧信号。每个连接独立分配 `stream_sequence`，终态仍由持久事件确认。

### 7.3 WebSocket

```text
client → subscribe(session_id, cursor)
client → submit_turn(SubmitTurn)
client → cancel_turn(CancelTurn)
client → approval_decision(ApprovalDecision)
server → snapshot(SessionSnapshot, cursor)
server → event(EventEnvelope)
server → error(ErrorObject)
```

升级 URL 固定 Session 和初始游标，旧客户端可以直接从当前 URL 开始接收原有事件。显式控制帧形如 `{"type":"subscribe","payload":{"session_id":"s","cursor":"s:4","request_id":"r1"}}`。`cursor` 和 `request_id` 可省略。成功回执以 `type: "snapshot"` 关联请求，`payload.snapshot` 与 HTTP 快照投影相同，`payload.cursor` 是本次校验后的回放起点。未指定游标时使用该快照最后序号。等待回执期间可能收到原订阅的事件。成功回执发送之后才启用新回放，错误保留原订阅。实时信号的 `stream_sequence` 继续在同一连接内递增。快照超出控制回执的 128 KiB 上限时，客户端可沿用 HTTP 快照端点和带游标的升级 URL。

`approval_decision` 使用与 HTTP `ApprovalDecision` 相同的字段。授权由同一运行时审批事务处理，审批绑定必须匹配握手 Session，随后核对主体、版本和幂等回执。成功回执的 `type` 为 `approval_resolved`，`payload` 沿用 HTTP 的审批标识与 `resolved` 状态。设备连接在握手时需要读权限，发送决定时需要写权限。来自浏览器 Origin 的设备请求复核握手中的 CSRF proof。专用 Approve 凭据继续通过原生 HTTP 使用，旧版能力审批仍使用其原有 HTTP 入口。

### 7.4 SSE

SSE 发送 Durable Event 和 Transient Signal，客户端先通过 HTTP 获取 Snapshot。持久事件使用 `Last-Event-ID` 或 cursor 续订。Transient Signal 的 JSON 事件 ID 只用于去重，SSE 帧不带 `id` 行，也不会推进持久游标。

`Token` 用 `payload.text` 携带正文增量，`payload.turn_state_version` 固定到该次执行版本，`payload.token_index` 标识同次执行中从 1 开始的增量次序。`ToolProgress` 只携带操作名和固定阶段 `started`、`completed`、`approval_required`、`denied`、`failed`。二者按会话归属交付，外层使用连接内的 `stream_sequence`。连接落后可以丢弃实时信号。消费者检测到增量断缺时仅展示连续后缀，重连时清空预览并按持久快照和游标同步。模型完整正文以已提交的助手消息为准。

## 8. Worker Protobuf

### 8.1 Package

```text
codeagent.v1.common
codeagent.v1.plugin
codeagent.v1.worker
codeagent.v1.client
```

### 8.2 Message 基线

```proto
syntax = "proto3";
package codeagent.v1.worker;

message HandshakeRequest {
  string plugin_id = 1;
  string plugin_version = 2;
  string host_api_range = 3;
  string runtime_kind = 4;
  string protocol_version = 5;
  string capability_digest = 6;
  bytes launch_nonce = 7;
}

message HandshakeResponse {
  bool accepted = 1;
  repeated string capabilities = 2;
  string protocol_version = 3;
  string error_code = 4;
  bytes launch_nonce = 5;
}

message InvokeRequest {
  string request_id = 1;
  string trace_id = 2;
  string session_id = 3;
  string turn_id = 4;
  string capability = 5;
  bytes input = 6;
  int64 deadline_unix_ms = 7;
  string cancellation_token = 8;
  string idempotency_key = 9;
}

message InvokeResponse {
  string request_id = 1;
  string status = 2;
  bytes output = 3;
  Error error = 4;
  Usage usage = 5;
  string side_effect_state = 6;
  int64 duration_ms = 7;
}

message InvokeChunk {
  string request_id = 1;
  int64 stream_sequence = 2;
  bytes chunk = 3;
  string terminal_status = 4;
  string resume_token = 5;
}

message CancelRequest {
  string request_id = 1;
  string cancellation_token = 2;
  string reason = 3;
}

message HealthReport {
  string status = 1;
  string protocol_version = 2;
  repeated string capabilities = 3;
  uint32 concurrency = 4;
  double error_rate = 5;
  double p95_latency_ms = 6;
  ResourceUsage resource_usage = 7;
}

message Usage {
  uint64 input_tokens = 1;
  uint64 output_tokens = 2;
  uint64 cached_tokens = 3;
  double estimated_cost = 4;
}

message ResourceUsage {
  uint64 memory_bytes = 1;
  uint64 cpu_millis = 2;
  uint32 active_calls = 3;
  uint64 file_bytes = 4;
}

message Error {
  string code = 1;
  string message = 2;
  bool retryable = 3;
  int64 retry_after_ms = 4;
  map<string, string> details = 5;
}

message StateMigrationRequest {
  string plugin_id = 1;
  string from_version = 2;
  string to_version = 3;
  string state_digest = 4;
  int64 deadline_unix_ms = 5;
  optional string request_id = 6;
  optional bytes input_state = 7;
  optional string candidate_schema_digest = 8;
  optional string candidate_package_digest = 9;
  optional string source_schema_digest = 10;
  optional string source_package_digest = 11;
}

message StateMigrationResponse {
  bool migrated = 1;
  string state_digest = 2;
  Error error = 3;
  optional string request_id = 4;
  optional bytes output_state = 5;
  optional string candidate_package_digest = 6;
  optional string candidate_schema_digest = 7;
}

message StateRestoreRequest {
  string request_id = 1;
  string plugin_id = 2;
  string plugin_version = 3;
  string package_digest = 4;
  string schema_digest = 5;
  optional uint64 activation_revision = 6;
  string state_digest = 7;
  bytes state = 8;
  int64 deadline_unix_ms = 9;
}

message StateRestoreResponse {
  bool restored = 1;
  string request_id = 2;
  string plugin_id = 3;
  string plugin_version = 4;
  string package_digest = 5;
  string schema_digest = 6;
  optional uint64 activation_revision = 7;
  string state_digest = 8;
}

message ShutdownRequest {
  string request_id = 1;
  string reason = 2;
}
```

Worker 使用用户专属 Unix domain socket 或 Windows named pipe，不监听公共 TCP。管理器在握手中校验一次性 launch nonce，连接关闭后 nonce 立即失效。

`MigrateState` 只在声明迁移的候选 Worker 已认证调用连接上执行一次。请求绑定已验签目标包、版本与 Schema 摘要，以及宿主读取的来源版本、包、Schema 和状态摘要。状态为最多 64 KiB 的 UTF-8 JSON 原始字节，使用 SHA-256 核对，宿主不会提供文件或数据库权限。调用最长 10 秒，并受 Manifest 更短期限约束。只返回摘要的旧回执、身份不匹配、超时或取消会撤下候选。通过传输校验的输出交给应用层独立验证目标 Schema，再按升级事务发布。

显式启用快照恢复的控制 Worker 还实现 `RestoreState`。宿主在同一已认证连接上发送一次最多 64 KiB 的快照，绑定插件 ID、版本、签名包摘要、Schema 摘要、选版 revision 和正文 SHA-256。请求和回执都必须带 revision，首次初始化使用 `0`。Worker 加载到内存后原样确认这些标识及请求 ID。宿主随后发出 `Health`，确认协议、能力与实时健康状态后才允许实例就绪。缺失、错误或超时的回执及健康检查失败均关闭连接。升级候选通过 `MigrateState` 生成结果，宿主验签、校验并暂存后以即将提交的 revision 恢复候选，再开始切流事务。

启用状态文本工具时使用 `InvokeStatefulText`。请求附带同一签名包、Schema、活动版本 revision 与私有状态 revision 及摘要，正文限 64 KiB。返回成功结果可以携带一份完整的新 JSON 快照及摘要，失败结果不能提议变更。宿主先验签、校验原快照与输入身份，再独立验证建议正文。当前 Turn、活动版本和状态 revision 仍有效时，宿主在 SQLite 同事务提交私有状态和可重放的输出回执，提交后才交付结果。断线或重试复用同一 Turn 的同一调用身份。

### 8.3 WASM Host

Wasmtime Host 只开放 Manifest 和 Policy 允许的导入函数。每个实例设置线性内存、fuel、并发和 wall-clock deadline。超限时终止当前调用，写入错误和健康状态，并由管理器决定重启或回滚。

## 9. JSON Schema Registry

目录固定为：

```text
commons/contracts/schemas/codeagent/v1/common/*.schema.json
commons/contracts/schemas/codeagent/v1/plugin/*.schema.json
commons/contracts/schemas/codeagent/v1/worker/*.schema.json
commons/contracts/schemas/codeagent/v1/client/*.schema.json
```

每个 Schema 必须包含 `$id`、`$schema`、`title`、`version`、`type`、`required`、`properties`、`additionalProperties` 和 `x-codeagent-compatibility`。首版 DTO 严格拒绝未知字段。新增字段必须可选，删除字段需要主版本升级。

发布包同时包含 JSON Schema、Protobuf descriptor set、Manifest Schema 和校验摘要。服务端启动时校验 Registry 版本和摘要，失败时阻止相关协议或插件启动。

## 10. 关键时序

### 10.1 Submit Turn

```text
认证 → Session/Workspace 权限
→ 幂等查询 → 队列容量检查
→ 创建 Turn 和 QueueEntry 同一事务提交
→ 获取执行租约 → 应用编排选择能力并固定版本
→ 注入 KernelService → Kernel 执行
→ 持久化消息、调用账本和领域事实
→ 发布 Durable Event 与 Transient Signal
→ 返回 TurnHandle
```

### 10.2 Approval

```text
Tool Schema 校验 → Policy
→ RequireApproval → ApprovalRequested 持久化
→ 客户端提交决定 → 校验主体、版本、参数摘要和过期时间
→ Approved/Denied 持久化 → 继续调用或结束 Turn
```

SQLite 运行时审批入口允许原会话所有者、受信任启动器和持有专用本机审批凭据的操作者提交决定。评估时将审批绑定到当前主体、参数和 Turn 版本。普通设备通过读权限查询自己会话中当前等待且未过期的审批。回执包含审批、Session、Turn、等待版本、Unix 秒到期时间、插件及版本、能力、动作、风险、权限和参数摘要。不存在待处理审批时返回 `null`。浏览器提交决定时沿用同源和 CSRF 验证。注册设备、会话归属、等待版本和当前检查点在写事务中核对，决定审计记录真实设备标识。重启后可重放相同的幂等回执，实际授权仍需通过当前进程的权限门禁和持久版本校验。

受信任宿主原子提交等待版本、签名检查点和待审批请求。运行时签发的 `ApprovalRequested` 包含插件及版本、能力、动作、风险、权限和参数摘要，原参数不进入会话事件。通过 `ApprovalDecision` 提交决定时，客户端输入仅包含请求标识、幂等键、审批标识、决定和等待版本。决定提交后返回原始幂等回执，应用调度器读取结果并在原 Session 的执行槽续跑。普通设备的写权限限定为其会话的运行时 `respond`，可信启动器仍独立负责能力评估、旧版决定及授权。

续跑前校验检查点签名，并重新核对原授权、当前 Policy 和 Provider 配置。持久层在同一事务中校验审批与检查点的关联、主体、Turn 版本、期限及批准审计，并消费检查点一次。已提交的拒绝或取消决定会结束 Turn，即使调度器在时限之后才处理。没有终止决定时，审批过期会暂停 Turn 并保留检查点。原输入和已完成的模型步骤不参与重播。通过独立旧版评估接口签发的审批继续提供旧版完整绑定请求和回执。

审批窗口先于原 Turn 总时限到期时，受信任启动器和持专用凭据的本机审批 CLI 均可重新申请。调度器重验当前授权和 Provider 配置，使用原进度、预算及 deadline 换发签名检查点，并在同一事务中提交 `WaitingApproval`、新审批和幂等回执。已消费或因未知副作用暂停的检查点拒绝换发。托管审批凭据只授权原生运行时 `respond`、`renew` 和续期候选读取。普通设备的续期权限保持关闭。

原生续期候选查询要求受信任启动器或专用 Approve 凭据，拒绝带浏览器 Origin 或 Fetch Metadata 的请求。服务在读事务中核对审批过期、暂停版本、执行槽、签名检查点归属和原 Turn 剩余时限，只返回 `approval_id`、`session_id`、`turn_id` 和 `turn_state_version`。每页按 Turn ID 顺序扫描至多 16 条，`next_after` 指向本次扫描的继续位置。过滤后的空页仍可能有后续游标。响应禁止缓存。读取不会续期、提交决定或产生持久事实。续期命令按当前 Policy、Provider 和预算复验候选。 [ApprovalRenewalPage](../commons/contracts/schemas/codeagent/v1/client/ApprovalRenewalPage.schema.json)

### 10.3 Recovery

```text
打开 SQLite → 校验迁移和备份
→ 启动可信状态插件 → 加载 Session Snapshot
→ 回放 Durable Event → 检查 Invocation Ledger
→ 重建 Turn Lease → Resume/Retry/Reconcile/Suspended
```

### 10.4 Blue-Green Upgrade

```text
校验包、签名和 Manifest → 启动候选版本
→ Worker 握手或 WASI 实例化 → Host 健康检查
→ PluginManagerService 发布路由 → 后续 Turn 绑定候选版本
→ 旧版本 Draining → 排空或 60 秒超时暂停
→ 切换完成或回滚
```

## 11. 兼容性与验收

编码前必须完成以下检查。

- Rust Trait、DTO、错误枚举和 Protobuf 字段编号通过契约测试。
- JSON Schema Registry 能校验所有示例请求、响应和事件。
- HTTP、WebSocket 和 SSE 使用同一 Event Envelope 语义。
- Durable Event 的 `(session_id, sequence)` 唯一约束通过并发测试。
- Worker 重连、取消、超时和未知副作用测试通过。
- API 废弃接口保留两个小版本周期。
- 迁移失败、插件签名失败和未知字段配置失败都会阻止相关能力启动。
- 文档链接、标题层级、代码围栏和表格格式通过 Markdown 检查。
