## Why

`session-management` 插件的 `codeagent` 组件（会话生命周期、消息、元数据、压缩、文件历史、worktree、cwd、用量、循环检测）发布的 Cordis 通知事件沿用各自的裸名（`session/created`、`compact/completed`、`message/removed` …），与其他域已迁移到「`域/事件` + `EventEnvelope<Properties>`」的事件（`hook-management/session.hook_execution`、`permission-approval/request.asked`）不一致：

- 事件名没有域前缀，`session/…`、`message/…` 这类名字与其他插件的同名事件无法从名字上区分归属。
- 每个载荷都自带 `session_id: SessionId`，订阅方各写各的会话归属；没有统一外层就没有统一的来源、时间戳与可见性。
- 契约里同一会话的事实被拆在载荷内层，无法用统一方式按会话路由或过滤。

## What Changes

- `codeagent` 组件发布的全部 Cordis 事件（本仓契约 27 个 + 外部契约仓 5 个）的 `NAME` 统一改为 `session-management/<原名称>`，原名称保持不变。
- 其中 27 个 `emit` 通知事件的 `Args` 改为 `EventEnvelope<T>`：`T` 是原载荷去掉 `session_id` 后的业务属性，会话归属写到外层 `session_id`，`source` 固定 `session-management`，标识与时间戳由发布方生成。8 个 waterfall 事件只改名，`Args` 保持原样（框架约定 waterfall 不使用外层）。
- `post/session-meta-change` 与 `pre/session-meta-change` 共用 `MetaChangePayload`；pre 是 waterfall 需要保留 `session_id`，因此为 post 新增去掉 `session_id` 的 `MetaChangeAppliedPayload`。
- 契约新增 `SessionEventEnvelope` 读取辅助，让订阅方从外层取回类型化的 `SessionId`。
- 发布侧新增统一外层组装辅助（UUIDv7 布局标识、RFC 3339 毫秒时间），业务模块与 Cordis 适配层共用。
- 对外 SSE 事件名与载荷形状不变；投影从外层取 `sessionID`。
- 同步更新工作区内所有订阅方（context-management、hook-management、permission、ecosystem-compatibility、task-jobs、model-selection、agent-runtime、agent-coordination、workspace-management、bootstrap）及其测试。

## Capabilities

### New Capabilities

- `session-management-event-envelope`：`session-management` 通知事件的命名、统一外层与属性去会话标识的契约，以及订阅方读取会话归属的方式。

### Modified Capabilities

无已发布的 openspec/specs 条目。

## Impact

- 外部契约仓 CodeAgentContracts：`crates/context-management-contracts` 中 `SessionCreatedEvent`、`SessionStateRestoredEvent`、`SessionClosedEvent`、`SessionDeletedEvent`、`MessageCreatedEvent` 及其载荷；需单独提交并合入后刷新本仓 `Cargo.lock`。
- 本仓契约：`crates/core/contracts/context-management-contracts`（事件定义、载荷、`SessionEventEnvelope`、新增 `core-domain-events` 依赖）。
- 本仓插件：`crates/core/plugins/context-management/session-management`（发布方、端口签名、SSE 投影、测试）。
- 订阅方：`crates/core/plugins/infrastructure/workspace-management`、`tools-and-extensions/hook-management`、`tools-and-extensions/ecosystem-compatibility`、`task-jobs`、`model-management/model-selection`、`execution-and-scheduling/agent-runtime`、`execution-and-scheduling/agent-coordination`、`agent-permissions-and-security/permission`、`crates/core/bootstrap`。
- 不改对外 SSE 事件、HTTP 接口与 `core-openapi`。
