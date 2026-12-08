# Agent协同 · Agent Team 设计：接口设计（内部 trait 与对外 REST）

> 本文是 [Agent协同 · Agent Team（团队）设计](../team.md) 的一部分，包含原设计文档的第 3.1.6.6 节的「1. 内部 trait 契约」与「2. 对外 API 接口设计」。各章内容原样保留，章节编号沿用拆分前的设计文档。

## 3.1.6.6 接口设计

**实现状态**：✅ 团队端口与服务槽已落地（`AgentCoordinationService` / `codeagent.agent.coordination`，13 个方法）；⛔ 5 个团队 REST 路由与 13 类 `team.*` 事件**未落地**（`core-wire::events::team` 有 DTO 但没有发射方，bootstrap 没有 `EventMapping`，`core-openapi::v2::team` 没有路由注册）；Task 侧 `TaskService` 未落地。本节其余内容描述的是落地后的目标形态。

**Team 侧已落地**（`AgentTeam` 端口 13 方法、六层内部 trait、四个工具、档案/邮箱持久化）；**Task 侧未落地**（`TaskService` 由 `TaskRuntimePort` + `DisabledTaskRuntime` 占位）。不可用时的降级规则：Task 不可用 → 成员工作轮照常后台推进（`MemberLedger` 记账），只是不登记任务、不产出任务通知；团队本身不依赖 Task 即可运行，成员结果取自会话转录与成员台账。

3.1.6.6 分四部分（§1～§2 在本文件，§3～§4 见 [SSE 事件与映射](13-events-and-sse.md)）：

| 小节 | 内容 | 契约来源 | 状态 |
|---|---|---|---|
| §1 | 内部 trait（crate 内部端口，六层） | 本设计（无 wire 类型） | ✅ 已落地 |
| §2 | 对外 API（5 个 REST，`/api/v2` 前缀） | `core-openapi::v2::team` + `core-wire` | 🟡 契约已存在，⛔ 无实现 |
| §3 | SSE 事件（13 类） | `core-wire::events::team` | 🟡 契约已存在，⛔ 无发射方 |
| §4 | 与 SSE/HTTP 的对应关系（取代原独立控制通道小节） | — | — |

### 1. 内部 trait 契约（六层）

> 六层都是 **crate 内部端口**，不发布服务槽；跨插件可见的面只有 `AgentTeam`（经 `AgentCoordinationService` 发布，签名见 §2.2）。所有方法返回 `BoxFuture<'a, Result<T, AgentCoordinationError>>`（对象安全），标识一律 `core_contracts::SessionId`/`AgentId`；上游只有服务槽，不使用 `lookup_service`/`try_service`/`peek_service`。

| 层 | 端口 | 实际方法签名 | 上游 |
|---|---|---|---|
| 档案 | `TeamArchive` | `load(team_name) -> TeamManifest`、`list() -> Vec<TeamManifest>`、`scan() -> Vec<TeamScanEntry>`（默认实现转 `list`）、`save(manifest, expected_revision) -> TeamManifest`、`delete(team_name)` | `FileSystemService`（原子写/读）；`TeamPaths::ensure_team_dir` 建目录 |
| 邮箱 | `Mailbox` | `append(team_name, recipient, sender, NewMailboxEntry) -> u64`、`pending(team_name, recipient_session, recipient, limit) -> Vec<MailboxEntry>`、`mark_read(team_name, recipient_session, recipient, sender, seq)` | `StorageService::append_jsonl` + `FileSystemService::list_dir` + `SessionMetaService`（收件人游标） |
| 身份 | `IdentityResolver` | `resolve(session_id) -> Option<Identity>`、`bind(session_id, MembershipPointer)`、`unbind(session_id)` | `SessionMetaService`（六键指针）+ `TeamArchive` |
| 位置 | `LocationAdapter` | `resolve_location(requested: RuntimeLocation, state: &TeamSessionState) -> Result<RuntimeBackend, AgentCoordinationError>`（**同步**：纯本地判定，无 future、无 I/O） | 无 |
| 生命周期 | `MemberLifecycle` | `spawn(SpawnMember) -> MemberInfo`、`mark_idle(team_name, member_name, round_summary)`、`mark_status(team_name, member_name, status: MemberStatus)`、`running_rounds(team_name, member_name) -> u32`、`wake_leader(leader_session, leader_options: AgentOptions, wake_prompt: &str) -> bool` | `SessionService`、`AgentRuntimeService`、`TeamArchive`、`Mailbox`、`MemberLedger` |
| 审批 | `ApprovalBridge` | `resolve_ask_identity(session_id, agent_id) -> AskIdentity`、`reply_ask(request_id, choice: ApprovalChoice)` | `IdentityResolver` + **`ApprovalReplyPort`** |

> **`ApprovalBridge` 的上游改口径**：原稿写上游是 `PermissionApprovalService`（`permission-approval` 插件）。
> 该插件 crate **不可依赖**（跨插件生产依赖被 `check_plugin_boundaries.py` 禁止），因此契约 crate 只声明一个最小端口
> `ApprovalReplyPort::reply(request_id, choice)` + `ApprovalChoice::{Once, Always, Reject}` + `ApprovalReplyError`；
> 宿主把 `permission-approval` 适配到它，缺席时注入 `UnavailableApprovalReply`（一切答复按 `ApprovalUnavailable` 拒绝）。
> `reply_ask` 只做**一次转交**：不重试、不补默认值、不根据历史答复改写选择；`ApprovalReplyError` 是
> `#[non_exhaustive]`，`NotFound`/`Conflict`/`InvalidInput` 都收敛为固定说明的 `Internal`。

> **成员工作轮与任务登记**：成员派生时经 `TaskRuntimePort::register(TaskRegistration { kind: LocalAgent, .. })`
> 登记任务（Task 不可用则不登记，`MemberInfo::task_id` 为 `None`），随后 `mark_running`；停止经
> `TaskRuntimePort::stop(task_id, CancelOrigin)`。**成员状态与 Task 执行状态独立**：成员状态只有
> `running`/`idle`/`shutdown_requested`，Task 状态是 `Pending → Running → Completed | Failed | Stopped`；
> settle 后成员转 `Idle`，而该成员的 Task 可能仍是 `Running`。`task.subagent_idle` 由 Task 在并发计数归零时发出。

### 2. 对外 API 接口设计（5 个 REST）

| 项 | 值 |
|---|---|
| 契约模块 | `core-openapi::v2::team`（5 个接口）；请求/响应类型来自 `core-wire` |
| 路径前缀 | 本文统一写 `/api/v2/...`；**宿主同时挂 `/api/v1/...`**，同一组 handler、同一错误信封，两版行为一致 |
| 实现归属 | 由 Collaboration 插件（包 `agent-collaboration`）在 apply 阶段注册：`HttpServerService::registrar()` 取到 `HttpRegistrar`，再逐个 `HttpRegistrar::register(ctx, Method::GET, "/api/v2/team", handler)`（路径支持 Axum 风格捕获，入参用 `plugin_http::{Path, Query, Json}`）。**Task/Team 契约已合入设计（合并设计 §2.6），代码待落地**：Collaboration 包未创建，也没有任何路由注册 |
| 鉴权 | 宿主/server 统一承担，插件只做资源级校验。合并设计 §2.6 给出的路由授权范围：`GET /team` → `sessions:read`；`POST .../shutdown`、`DELETE .../members/{memberName}` → `sessions:write`；`PUT .../members/modes` → `team:write`；`POST .../messages` → **限 internal** |
| 错误信封 | `plugin-http` 的 `ApiError`：`{"error":{"code":<ApiErrorCode>,"error_code":<reason>,"message":…,"details":{…}}}`。`code` 是固定枚举（`invalid_request` / `not_found` / `server_error` 等，状态码组合受 `allows_status` 约束）；`error_code` 由 `with_error_code` 显式给出，否则按路径域名推导（`/api/v2/team/...` → `team.<code>`） |
| 错误码写法 | 下表的"语义码"是本设计的稳定标签。`plugin-http` 内**没有同名大写枚举变体**，落地时按 `ApiErrorCode` + `error_code` 两层表达。**不使用** 409 `ALREADY_REQUESTED`、`NOT_RUNNING` 这类码：契约没有 |

#### 2.1 `team.list` —— 查询团队列表

| 属性 | 值 |
|---|---|
| API 名称 | 查询团队列表 |
| 契约 id | `team.list` |
| Method + Path | `GET /api/v2/team`（v1：`GET /api/v1/team`） |
| 入参 | 无 |
| 出参 | `TeamSummary[]` —— **裸数组**，不是 `{ teams: [...] }` 包一层 |
| 调用方 | SDK 客户端 / TUI |
| 实现归属 | Collaboration 插件（`agent-collaboration`）用 `HttpRegistrar::register(ctx, Method::GET, "/api/v2/team", handler)` 注册；**契约已合入设计，代码待落地**（当前无实现） |
| 备注 | 数量字段是 **f64**；`memberCount` **不含 team-lead**；**结构里没有 `leader` 字段**（旧稿的 `leader` 是自造字段，已删除） |

出参示例：

```json
[
  { "name": "refactor-team", "memberCount": 3.0, "runningCount": 2.0, "idleCount": 1.0 }
]
```

`TeamSummary` 字段：

| 字段 | 类型 | 必填 | 取值范围 | 含义 |
|---|---|:---:|---|---|
| `name` | string | 是 | 团队名 | 团队标识（即 `{config_home}/teams/` 下的目录名） |
| `memberCount` | number（f64） | 是 | ≥ 0 | 成员总数，**不含 team-lead** |
| `runningCount` | number（f64） | 是 | ≥ 0 | 有活动 Run 的成员数 |
| `idleCount` | number（f64） | 是 | ≥ 0 | 无活动 Run 的成员数 |

错误码：

| HTTP | 语义码 | `ApiErrorCode`（wire） | `error_code` | 触发条件 |
|:---:|---|---|---|---|
| 500 | INTERNAL | `ServerError`（`server_error`） | `team.server_error` / `server.error` | 团队目录不可读、档案解析失败等 |

备注：

- 契约**没有会话维度参数**（无 `sessionID`、无 query），因此返回宿主可见的全部团队；"按会话取团队"若要对外需先改 `core-openapi`（**待落地**）。
- 语义码只列 500：该接口无入参，不存在 400；没有团队时返回 `[]`，不是 404。

#### 2.2 `team.set_member_modes` —— 批量设定成员权限模式

| 属性 | 值 |
|---|---|
| API 名称 | 批量设定成员权限模式 |
| 契约 id | `team.set_member_modes` |
| Method + Path | `PUT /api/v2/team/{teamName}/members/modes`（v1 同构） |
| 入参 | body `{ changes: [ { memberName, mode } ] }` |
| 出参 | `{ success, team_name, updated_count, changes: [ { member_name, mode } ] }` |
| 调用方 | SDK 客户端 / TUI |
| 实现归属 | Collaboration 插件用 `HttpRegistrar::register(ctx, Method::PUT, "/api/v2/team/{teamName}/members/modes", handler)` 注册；**契约已合入设计，代码待落地**（当前无实现） |
| 备注 | **入参 camelCase、出参 snake_case**——这是契约原样，不要"统一风格"。契约没有逐项错误字段，因此只能整批成功或整批失败 |

入参字段：

| 字段 | 类型 | 必填 | 取值范围 | 含义 |
|---|---|:---:|---|---|
| `teamName` | string（path） | 是 | 团队名 | 路径参数 |
| `changes` | array（body） | 是 | 非空 | 要变更的成员与目标档位 |
| `changes[].memberName` | string（body） | 是 | 名册内成员名 | 目标成员 |
| `changes[].mode` | string（body） | 是 | 六档之一 | 目标权限模式 |

入参示例：

```json
{
  "changes": [
    { "memberName": "researcher", "mode": "acceptEdits" },
    { "memberName": "coder", "mode": "plan" }
  ]
}
```

`mode` 六档（`PermissionMode`，serde camelCase；id 字符串与枚举一一对应）：

| 取值 | 枚举 | 对 `Ask` 的处理 |
|---|---|---|
| `default` | `PermissionMode::Default` | 保持 `Ask`，逐次询问 |
| `plan` | `PermissionMode::Plan` | 只读放行，写操作拒绝 |
| `acceptEdits` | `PermissionMode::AcceptEdits` | 工作目录内的非只读操作放行 |
| `bypassPermissions` | `PermissionMode::BypassPermissions` | 放行（受 `CODEAGENT_DISABLE_BYPASS_PERMISSIONS_MODE` 约束） |
| `dontAsk` | `PermissionMode::DontAsk` | 拒绝 |
| `auto` | `PermissionMode::Auto` | 走分类器，`AutoClassify::{Allow, Deny, Ask}` |

出参示例：

```json
{
  "success": true,
  "team_name": "refactor-team",
  "updated_count": 2.0,
  "changes": [
    { "member_name": "researcher", "mode": "acceptEdits" },
    { "member_name": "coder", "mode": "plan" }
  ]
}
```

出参字段：

| 字段 | 类型 | 必填 | 取值范围 | 含义 |
|---|---|:---:|---|---|
| `success` | bool | 是 | `true` | 整体结果；失败一律走错误信封 |
| `team_name` | string | 是 | 团队名 | 回显团队 |
| `updated_count` | number（f64） | 是 | ≥ 0 | **实际发生档位变更**的成员数（同档重复不计） |
| `changes` | array | 是 | `[{member_name, mode}]` | 逐项回执，按 `member_name` 与入参 `changes` 对应（顺序保证**待落地**，契约未声明） |
| `changes[].member_name` | string | 是 | 成员名 | 回显成员名 |
| `changes[].mode` | string | 是 | 六档之一 | 回显生效后的档位 |

错误码：

| HTTP | 语义码 | `ApiErrorCode`（wire） | `error_code` | 触发条件 |
|:---:|---|---|---|---|
| 400 | INVALID_INPUT | `InvalidRequest`（`invalid_request`） | `team.invalid_request` | `changes` 为空、`mode` 不在六档、`memberName` 为空 |
| 404 | TEAM_NOT_FOUND | `NotFound`（`not_found`） | `team.not_found` | `teamName` 不存在 |
| 404 | SESSION_NOT_FOUND | `NotFound`（`not_found`） | `team.not_found` | 成员会话已不存在（细分 reason **待落地**：契约只用 404 一类） |
| 500 | INTERNAL | `ServerError`（`server_error`） | `team.server_error` | session-meta 写入失败等 |

备注：

- 落点：`SessionPermissionModeSwitchService::set_session_permission_mode(ModeSelection)`，持久化到 session-meta `(plugin_name="codeagent.permission", name="permission_mode")`；写要求会话 Active，否则 `MetaError::NotActive`。
- 变更成功 emit `team.member.mode.changed`（`previous_mode` / `current_mode` / `changed_by`）。
- 整批语义（合并设计 §2.3.3 "批量权限变更先校验全部成员和 6 个模式，单档案版本原子提交并发相应变更事件"）：先校验全部 `memberName` 与六档，任一不在册或档位非法即整批失败；REST 契约没有逐项错误字段，部分成功无法表达（若要支持需先补契约，**待落地**）。
- 提交按单个团队档案 `revision` 原子完成，成功后才发 `team.member.mode.changed`。

#### 2.3 `team.member.shutdown` —— 请求成员退出

| 属性 | 值 |
|---|---|
| API 名称 | 请求成员退出 |
| 契约 id | `team.member.shutdown` |
| Method + Path | `POST /api/v2/team/{teamName}/members/{memberName}/shutdown`（v1 同构） |
| 入参 | 只有 path：`teamName`、`memberName` |
| 出参 | `{ team_name, member_name, status }` |
| 调用方 | SDK 客户端 / TUI |
| 实现归属 | Collaboration 插件用 `HttpRegistrar::register(ctx, Method::POST, "/api/v2/team/{teamName}/members/{memberName}/shutdown", handler)` 注册；**契约已合入设计，代码待落地**（当前无实现） |
| 备注 | "已请求退出" ≠ "已退出"；出参**只有** `team_name` / `member_name` / `status` 三个字段——旧稿的 `result`（含"已终止/未终止"两取值）、`reason`、`memberName` 都不在契约里，`member_name` 是 snake_case |

出参示例：

```json
{ "team_name": "refactor-team", "member_name": "researcher", "status": "shutdown_requested" }
```

出参字段：

| 字段 | 类型 | 必填 | 取值范围 | 含义 |
|---|---|:---:|---|---|
| `team_name` | string | 是 | 团队名 | 回显团队 |
| `member_name` | string | 是 | 成员名 | 回显被请求退出的成员 |
| `status` | string | 是 | `running` / `idle` / `shutdown_requested` | 与 `team.member.status.changed` 的 `member_status` 同域；本接口成功返回 `shutdown_requested` |

错误码：

| HTTP | 语义码 | `ApiErrorCode`（wire） | `error_code` | 触发条件 |
|:---:|---|---|---|---|
| 404 | TEAM_NOT_FOUND | `NotFound`（`not_found`） | `team.not_found` | `teamName` 不存在 |
| 404 | SESSION_NOT_FOUND | `NotFound`（`not_found`） | `team.not_found` | 成员会话不存在 |
| 500 | INTERNAL | `ServerError`（`server_error`） | `team.server_error` | 消息箱写入失败等 |

备注：

- 流程：`AgentTeam::shutdown_member` 经 `Mailbox::append` 投递 `close_request` 消息 → 成员模型决策（可拒绝并说明）→ 接受后等当前操作返回（`wait_submission`）→ `abort` → `dispose` → `TaskService::stop(ctx, TaskId, CancelOrigin)`。
- 重复请求返回同一个 `status`（幂等），**不报冲突**：契约没有 409。
- 出参 `status` 的语义就是"已登记的成员状态值"，不代表成员已经结束运行；成员状态与 Task 执行状态互相独立。

#### 2.4 `team.member.terminate` —— 强制终止成员

| 属性 | 值 |
|---|---|
| API 名称 | 强制终止成员 |
| 契约 id | `team.member.terminate` |
| Method + Path | `DELETE /api/v2/team/{teamName}/members/{memberName}`（v1 同构） |
| 入参 | 只有 path：`teamName`、`memberName` |
| 出参 | `{ team_name, member_name, status }`（与 2.3 **同结构**） |
| 调用方 | SDK 客户端 / TUI |
| 实现归属 | Collaboration 插件用 `HttpRegistrar::register(ctx, Method::DELETE, "/api/v2/team/{teamName}/members/{memberName}", handler)` 注册；**契约已合入设计，代码待落地**（当前无实现） |
| 备注 | 出参只有 `team_name` / `member_name` / `status` 三个字段（与 2.3 同结构，没有 `result` / `reason`）；收敛要三处一致（名册、session-meta 成员指针、`TaskRecord`），最后 emit `team.member.terminated` |

出参示例：

```json
{ "team_name": "refactor-team", "member_name": "researcher", "status": "terminated" }
```

出参字段：

| 字段 | 类型 | 必填 | 取值范围 | 含义 |
|---|---|:---:|---|---|
| `team_name` | string | 是 | 团队名 | 回显团队 |
| `member_name` | string | 是 | 成员名 | 回显被终止的成员 |
| `status` | string | 是 | **待落地** | 契约只声明 `String`，未给枚举；实现须在补 schema 时定死取值（示例中的 `terminated` 只是示意） |

错误码：

| HTTP | 语义码 | `ApiErrorCode`（wire） | `error_code` | 触发条件 |
|:---:|---|---|---|---|
| 404 | TEAM_NOT_FOUND | `NotFound`（`not_found`） | `team.not_found` | `teamName` 不存在 |
| 404 | SESSION_NOT_FOUND | `NotFound`（`not_found`） | `team.not_found` | 成员会话已被 dispose，无法收敛 |
| 500 | INTERNAL | `ServerError`（`server_error`） | `team.server_error` | abort/dispose 失败、档案写入失败等 |

备注：

- 顺序固定：`abort(member_session)` → `dispose(member_session)` → `TaskService::stop(ctx, TaskId, CancelOrigin)` → 名册 / session-meta 指针 / `TaskRecord` 三处收敛 → emit `team.member.terminated`。存在待解绑任务时返回部分收尾状态，不宣称所有动作都已完成。
- 对已经完全停止的成员重复终止：契约未定义，建议按幂等返回同一 `{team_name, member_name, status}`，不返回 409（**待落地**确认）。
- `abort` 是 Run 级：只中断活动 Run，不回收实例；实例回收必须显式 `dispose`。成员执行生命周期可以跨多个工作轮次（每次工作轮 = 一次 `run_agent` + `wait_submission`），工作轮结束只把成员置 `idle`，不结束执行生命周期。

#### 2.5 `team.sendMessage` —— 向成员发消息

| 属性 | 值 |
|---|---|
| API 名称 | 向成员发消息 |
| 契约 id | `team.sendMessage` |
| Method + Path | `POST /api/v2/team/{teamName}/messages`（v1 同构） |
| 入参 | body `{ recipientName, message, senderName? }` |
| 出参 | `{ success, recipientName }`，其中 `success` 是 `LiteralBool<true>` |
| 调用方 | SDK 客户端 / TUI |
| 实现归属 | Collaboration 插件用 `HttpRegistrar::register(ctx, Method::POST, "/api/v2/team/{teamName}/messages", handler)` 注册；**契约已合入设计，代码待落地**（当前无实现） |
| 备注 | 契约只支持**单发单个收件人**；没有"全体"广播，也没有 `summary` 必填要求（旧稿两项均已删除） |

入参字段：

| 字段 | 类型 | 必填 | 取值范围 | 含义 |
|---|---|:---:|---|---|
| `teamName` | string（path） | 是 | 团队名 | 路径参数 |
| `recipientName` | string（body） | 是 | 名册内成员名 | 收件成员 |
| `message` | string（body） | 是 | 自由文本 | 消息正文 |
| `senderName` | string（body） | 否 | 默认 `"user"` | 发送者标识；界面/宿主发起时保持默认 |

该请求类型**允许附加属性**（不做未知字段拒绝），附加属性原样透传；响应用 `LiteralBool<true>` 表示成功，因此**不存在 `success: false` 的响应**——失败一律走错误信封。

入参示例：

```json
{ "recipientName": "researcher", "message": "请审查 src/auth 模块的安全性", "senderName": "user" }
```

出参示例：

```json
{ "success": true, "recipientName": "researcher" }
```

出参字段：

| 字段 | 类型 | 必填 | 取值范围 | 含义 |
|---|---|:---:|---|---|
| `success` | bool（`LiteralBool<true>`） | 是 | 只能是 `true` | 投递成功标记 |
| `recipientName` | string | 是 | 成员名 | 回显收件人 |

错误码：

| HTTP | 语义码 | `ApiErrorCode`（wire） | `error_code` | 触发条件 |
|:---:|---|---|---|---|
| 400 | INVALID_INPUT | `InvalidRequest`（`invalid_request`） | `team.invalid_request` | `recipientName` 或 `message` 为空 |
| 404 | TEAM_NOT_FOUND | `NotFound`（`not_found`） | `team.not_found` | `teamName` 不存在，或收件人不在册（契约只有 404 一类，细分 reason **待落地**） |
| 500 | INTERNAL | `ServerError`（`server_error`） | `team.server_error` | 消息箱写入失败 |

备注：

- 写入路径：`Mailbox::append(team_name, recipient, sender, message)`，每 (发送者, 收件人) 一个文件、单写者，写入由 `FileStore::write_text` 保证原子替换。
- 投递成功 emit `team.inbox.message`（`team_name` / `recipient_name` / `sender_name` / `message_text` / `timestamp`）。

#### 2.6 没有 REST 契约的团队操作

下面五个操作**不对外提供 REST**，只经模型面工具或 crate 内部端口（`AgentTeam`）调用：

| 操作 | 现有入口 | 为什么没有 REST |
|---|---|---|
| `create_team` | `TeamCreate` 工具（`ToolDefinition(name="TeamCreate")`（执行体在定义内） → `AgentTeam::create_team`） | 建团队绑定 leader 的当前会话与 cwd，本身就是一次工具调用；REST 契约没有 leader 会话参数，补参数等于改 `core-openapi` |
| `disband_team` | `TeamDelete` 工具 → `AgentTeam::disband_team` | 解散要逐成员收敛（最多等 10 秒、每 500 毫秒检查，仍有活跃成员则返回名单），是长动作；REST 契约没有进度/等待语义，同步返回会挂住连接 |
| `list_teams` | `AgentTeam::list_teams`（`GET /api/v2/team` 只投影摘要） | 界面只需要 `name`/`memberCount`/`runningCount`/`idleCount`；完整档案含允许路径、worktree、订阅、先出计划等内部字段，不对外 |
| `create_member` | `Agent` / `SendMessage` 工具带团队参数 → 执行绑定分流到 `AgentTeam::create_member` | 建成员绑定 leader 会话与 cwd，还要登记 `TaskRecord`；REST 契约没有 leader 会话参数 |
| `get_member_detail` | 内部 trait `AgentTeam::get_member_detail`（模型面查询） | `core-wire` 里没有成员明细 DTO；要对内暴露必须先补 `core-wire` 再补 `core-openapi`（**待落地**） |

模型面入口走 `ToolDefinition`（执行体在定义内），界面入口走 5 个 REST，两者共享同一个内部 `AgentTeam` 实现，不复制业务逻辑。

