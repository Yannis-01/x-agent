# Agent协同 · Agent Team 设计：接口设计（内部 trait 与对外 REST）

> 本文是 [Agent协同 · Agent Team（团队）设计](../team.md) 的一部分，包含原设计文档的第 3.1.6.6 节的「1. 内部 trait 契约」与「2. 对外 API 接口设计」。各章内容原样保留，章节编号沿用拆分前的设计文档。

## 3.1.6.6 接口设计

**实现状态（2026-12-09）**：✅ 团队端口与服务槽已落地（`AgentCoordinationService` / `codeagent.agent.coordination`，13 个方法）；✅ **5 条团队 REST 已在协同插件内注册**（`src/http/team.rs`，与 2 条子代理恢复同属一个插件，共 7 条），错误信封统一 `ApiError`；✅ 13 类 `team.*` 事件已有发射方与 `EventMapping`（见 [SSE 事件与映射](13-events-and-sse.md)）；Task 侧由 `TaskJobsService` + 插件内的 `TaskJobsRuntime` 适配器接通。**遗留**：成员明细没有 REST（见 §2.6）。

**Team 侧已落地**（`AgentTeam` 端口 13 方法、六层内部 trait、四个工具、档案/邮箱持久化）；**Task 侧已接通**（槽在契约仓 `task-jobs-contracts`，插件内适配器；服务是必需依赖，缺席时代次停在 `Pending`、不进入装配）。成员**每一轮**经 `TaskRuntimePort::register` 登记一条 `kind = local_agent` 的任务，结算时 `finish` 写终态。装配规则：不存在“不登记任务”的降级形态——服务缺席时不发布服务槽、不注册工具与 REST，成员轮次不会发生；`DisabledTaskRuntime` 桩已删除，成员任务一律登记真实注册表。

3.1.6.6 分四部分（§1～§2 在本文件，§3～§4 见 [SSE 事件与映射](13-events-and-sse.md)）：

| 小节 | 内容 | 契约来源 | 状态 |
|---|---|---|---|
| §1 | 内部 trait（crate 内部端口，六层） | 本设计（无 wire 类型） | ✅ 已落地 |
| §2 | 对外 API（5 个 REST，`/api/v2` 前缀） | `core-openapi::v2::team` + `core-wire` | ✅ 已落地（插件内 `src/http/team.rs`） |
| §3 | SSE 事件（13 类） | `agent-coordination-contracts::team::events`（载荷复用 `core-wire::events::team`） | ✅ 声明 13 类、发射 5 类（成员状态/档位/终止、收件箱消息、团队删除）；其余 8 类待事实来源，见 [SSE 事件与映射](13-events-and-sse.md) |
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

> **成员工作轮与任务登记**：成员**每一轮**登记一条任务——`LifecycleLayer::spawn_member` 建会话、
> `run_agent` 受理之后按 `TaskRegistration { kind: LocalAgent, description: "<成员名> round",
> root_session_id / owner_session_id = leader 会话, parent_session_id = Some(leader 会话),
> tool_call: None, counts_as_subagent: false }` 调用 `TaskRuntimePort::register`，再把编号写回名册
> 成员行的 `task_id`。`MemberInfo::task_id` 与 `Member.task_id` 因此是**最近一轮**的编号。任务结算
> 在成员台账的结算 future 里完成：`Completed` / `Stopped` → `TaskTerminalStatus::Completed`，
> `Failed` / `Interrupted` / 未执行 / 等待出错 → `Failed`，摘要取回复正文、用量取运行报告。
> 终止路径按名册里的 `task_id` 请求一次 `TaskRuntimePort::stop(task_id, CancelOrigin::Parent)`
> （取消先于结算时结算 future 被丢弃，`finish` 不会被调用；两者真的相撞时由登记簿的"首个终态
> 生效"裁决）。任务运行时**不可用**时保持原降级：不调用 `register`、不产生 `task.*`、两个
> `task_id` 都是 `None`，成员推进与并发由插件内的成员台账（`MemberLedger`）与 `DispatchGate` 承担。
> **成员状态与 Task 执行状态独立**：成员状态只有 `running`/`idle`/`shutdown_requested`，一轮结束
> 把成员置 `idle`，同一轮的任务按上面的规则结算成终态，两者互不反推。

### 2. 对外 API 接口设计（5 个 REST）

| 项 | 值 |
|---|---|
| 契约模块 | `core-openapi::v2::team`（5 个接口）；请求/响应类型来自 `core-wire` |
| 路径前缀 | 本文统一写 `/api/v2/...`；**插件只注册 v2 路径**，宿主按精确路径匹配，没有自动的 v1 别名（需要 v1 的插件各自显式再注册一次，本插件没有） |
| 实现归属 | 由 `agent-coordination` 插件在 `apply` 阶段注册（`src/http/team.rs`）：`HttpServerService::registrar_for(ctx)` 取到 `HttpRegistrar`，再逐个 `HttpRegistrar::register(ctx, Method, path, handler)`；路径常量在 `src/http/mod.rs`，处理器闭包按代次捕获存活信号（代次退役后 503）。5 条团队路由与 2 条子代理恢复路由同属一个插件（共 7 条） |
| 鉴权 | 宿主/server 统一承担，插件只做资源级校验。处理器只读 `Extension<RequestPrincipal>`：缺席 401。**四个写路由（改档位 / 关闭 / 终止 / 发消息）都由 handler 从团队档案反查 leader 会话与 leader 代理标识来铸造 `CallerContext`**（宿主中间件已完成人类鉴权，REST 是可信入口，不伪造空调用方）。因此端口里的 leader 归属校验（`ensure_leader` / `may_message`）在 REST 路径上**永远通过**：归属校验本身不产生 403（旧稿的 403 行已删除）。**`Device` 身份只在插件能按会话定域时放行**：`GET /team` 不接受会话查询参数，`Device` 一律 403；其余六条路由（四条团队写 + 两条恢复）的路径参数是团队名/父会话标识，插件无法证明它属于设备所属用户，`Device` 同样一律 403 `forbidden`（`error.error_code = team.permission_denied`，`src/http/mod.rs::scoped_principal`，在读取档案与派发台账之前拒绝，对 Launcher 无影响）。团队不存在时档案读取失败按 404 `team.not_found`，旧档案缺 `leader_session` 时按 500 `team.server_error` |
| 错误信封 | 统一 `ApiError` 信封：`{"error":{"code","error_code","message","details"}}`。`error.code` 是 SDK 错误类别（`invalid_request` / `unauthorized` / `forbidden` / `not_found` / `conflict` / `server_error` / `service_unavailable`），`error.error_code` 是 `team.*` 稳定原因（例如 `team.invalid_request`），`details.cause` 继续带协调层的领域错误码 |
| 错误码写法 | 下表的"语义码"（`missing_field`、`team_not_found` 等）是领域稳定标签，放在 `details.cause`；HTTP 层按其分类映射到 `error.code` 与 `error.error_code`。**不使用** 409 `ALREADY_REQUESTED`、`NOT_RUNNING` 这类码：契约没有 |

#### 2.1 `team.list` —— 查询团队列表

| 属性 | 值 |
|---|---|
| API 名称 | 查询团队列表 |
| 契约 id | `team.list` |
| Method + Path | `GET /api/v2/team` |
| 入参 | 无查询参数：作用域完全由身份决定（`Launcher` 全集、`Device` 403） |
| 出参 | `TeamSummary[]` —— **裸数组**，不是 `{ teams: [...] }` 包一层 |
| 调用方 | SDK 客户端 / TUI |
| 实现归属 | 插件 `src/http/team.rs::list_teams`（`HttpRegistrar::register(ctx, Method::GET, TEAM_LIST_PATH, handler)`） |
| 备注 | 数量字段是 **f64**；`memberCount` **不含 team-lead**；**结构里没有 `leader` 字段**（旧稿的 `leader` 是自造字段，已删除）。端口签名是 `list_teams(session: Option<&SessionId>)`：`session_id` 给出时按会话收窄，省略时 `Launcher` 拿全集、`Device` 返回 403 |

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

| HTTP | `error.code` | `details.cause` | 触发条件 |
|:---:|---|---|---|
| 400 | `invalid_request` | —（处理器级固定文案） | `session_id` 为空串或带首尾空白 |
| 401 | `unauthorized` | —（处理器级固定文案） | 缺宿主鉴别出的调用者身份 |
| 403 | `forbidden` | —（处理器级固定文案） | 设备身份未点名会话 |
| 500 | `server_error` | `archive` / `archive_corrupt` | 团队目录不可读、档案解析失败等 |
| 503 | `service_unavailable` | `cancelled` 等 | 所属代次已退役 |

备注：

- 契约的查询参数是**可选**的 `session_id`；端口签名是 `list_teams(session: Option<&SessionId>)`。
  省略时按身份决定：`Launcher` 聚合档案里的每一支团队（全集），`Device` 403——"哪些会话属于这个用户"
  不在本插件的服务面里，宿主中间件才是权威。
- 没有团队时返回 `[]`，不是 404；没有入参（除可选查询）因此不存在其它 400 分支。

#### 2.2 `team.set_member_modes` —— 批量设定成员权限模式

| 属性 | 值 |
|---|---|
| API 名称 | 批量设定成员权限模式 |
| 契约 id | `team.set_member_modes` |
| Method + Path | `PUT /api/v2/team/{teamName}/members/modes` |
| 入参 | body `{ changes: [ { memberName, mode } ] }` |
| 出参 | `{ success, team_name, updated_count, changes: [ { member_name, mode } ] }` |
| 调用方 | SDK 客户端 / TUI |
| 实现归属 | 插件 `src/http/team.rs::set_member_modes`（`HttpRegistrar::register(ctx, Method::PUT, TEAM_SET_MEMBER_MODES_PATH, handler)`） |
| 备注 | **入参 camelCase、出参 snake_case**——这是契约原样，不要"统一风格"。契约没有逐项错误字段，因此只能整批成功或整批失败。**归属：只有本团队 leader 会话可以改档位**（`set_member_modes_as` 里的 `ensure_leader`），成员之间互相提权会绕过 leader |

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
| `changes` | array | 是 | `[{member_name, mode}]` | 逐项回执，按 `member_name` 与入参 `changes` 顺序对应（只回填实际变更的条目） |
| `changes[].member_name` | string | 是 | 成员名 | 回显成员名 |
| `changes[].mode` | string | 是 | 六档之一 | 回显生效后的档位 |

错误码：

| HTTP | `error.code` | `details.cause` | 触发条件 |
|:---:|---|---|---|
| 400 | `invalid_request` | `missing_field` / `invalid_mode` / 请求体错误 / 团队名不合法 | `changes` 为空、`memberName` 为空、`mode` 不在六档、请求体不是合法 JSON、团队名不是单段路径名 |
| 401 | `unauthorized` | —（处理器级固定文案） | 缺宿主鉴别出的调用者身份 |
| 403 | `forbidden` | —（处理器级固定文案） | `Device` 身份：本路由无法按会话定域（见「鉴权」） |
| 404 | `not_found` | `team_not_found` / `member_not_found` | `teamName` 不存在；任一成员不在册（整批失败） |
| 500 | `server_error` | `internal` / `archive` 等 | 档案已无 leader 会话（无法铸造调用方）、档案写入失败等。**不是 leader 的调用方在本路由上不可达**：handler 铸造的就是档案里的 leader |
| 503 | `service_unavailable` | `cancelled` 等 | 所属代次已退役 |

备注：

- 落点：`SessionPermissionModeSwitchService::set_session_permission_mode(ModeSelection)`，持久化到 session-meta `(plugin_name="codeagent.permission", name="permission_mode")`；写要求会话 Active，否则 `MetaError::NotActive`。
- 变更成功 emit `team.member.mode.changed`（`previous_mode` / `current_mode` / `changed_by`；`changed_by` 取已校验调用方的代理标识）。
- 整批语义（合并设计 §2.3.3 "批量权限变更先校验全部成员和 6 个模式，单档案版本原子提交并发相应变更事件"）：先校验全部 `memberName` 与六档，任一不在册或档位非法即整批失败；REST 契约没有逐项错误字段，部分成功无法表达。
- 提交按单个团队档案 `revision` 原子完成，成功后才发 `team.member.mode.changed`；`updated_count` 只统计实际变化的条目，一条都没变时不写档案。

#### 2.3 `team.member.shutdown` —— 请求成员退出

| 属性 | 值 |
|---|---|
| API 名称 | 请求成员退出 |
| 契约 id | `team.member.shutdown` |
| Method + Path | `POST /api/v2/team/{teamName}/members/{memberName}/shutdown` |
| 入参 | 只有 path：`teamName`、`memberName` |
| 出参 | `{ team_name, member_name, status }` |
| 调用方 | SDK 客户端 / TUI |
| 实现归属 | 插件 `src/http/team.rs::shutdown_member`（`HttpRegistrar::register(ctx, Method::POST, TEAM_MEMBER_SHUTDOWN_PATH, handler)`） |
| 备注 | "已请求退出" ≠ "已退出"；出参**只有** `team_name` / `member_name` / `status` 三个字段——旧稿的 `result`（含"已终止/未终止"两取值）、`reason`、`memberName` 都不在契约里，`member_name` 是 snake_case。**归属：只有本团队 leader 会话可以请求关闭** |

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

| HTTP | `error.code` | `details.cause` | 触发条件 |
|:---:|---|---|---|
| 400 | `invalid_request` | `missing_field` / 请求体错误 | 团队名不是单段路径名等入参问题 |
| 401 | `unauthorized` | —（处理器级固定文案） | 缺宿主鉴别出的调用者身份 |
| 403 | `forbidden` | —（处理器级固定文案） | `Device` 身份：本路由无法按会话定域（见「鉴权」） |
| 404 | `not_found` | `team_not_found` / `member_not_found` | `teamName` 不存在；成员不在册 |
| 500 | `server_error` | `internal` / `archive` / `mailbox` 等 | 档案已无 leader 会话、消息箱写入失败、档案写入失败等。**不是 leader 的调用方在本路由上不可达**：handler 铸造的就是档案里的 leader |
| 503 | `service_unavailable` | `cancelled` 等 | 所属代次已退役 |

备注：

- 流程：`AgentTeam::shutdown_member` 经 `Mailbox::append` 投递 `close_request` 消息 → 成员模型决策（可拒绝并说明）→ 接受后等当前操作返回（`wait_submission`）→ `abort` → `dispose` → `TaskRuntimePort::stop(task_id, CancelOrigin)`。
- 重复请求返回同一个 `status`（幂等），**不报冲突**：契约没有 409。
- 出参 `status` 的语义就是"已登记的成员状态值"，不代表成员已经结束运行；成员状态与 Task 执行状态互相独立。
- 成员不是 `Running` 时直接返回当前状态、不再投递消息（幂等依据是名册）。

#### 2.4 `team.member.terminate` —— 强制终止成员

| 属性 | 值 |
|---|---|
| API 名称 | 强制终止成员 |
| 契约 id | `team.member.terminate` |
| Method + Path | `DELETE /api/v2/team/{teamName}/members/{memberName}` |
| 入参 | 只有 path：`teamName`、`memberName` |
| 出参 | `{ team_name, member_name, status }`（与 2.3 **同结构**） |
| 调用方 | SDK 客户端 / TUI |
| 实现归属 | 插件 `src/http/team.rs::terminate_member`（`HttpRegistrar::register(ctx, Method::DELETE, TEAM_MEMBER_TERMINATE_PATH, handler)`） |
| 备注 | 出参只有 `team_name` / `member_name` / `status` 三个字段（与 2.3 同结构，没有 `result` / `reason`）；收敛要三处一致（名册、session-meta 成员指针、任务终态），最后 emit `team.member.terminated`。**归属：只有本团队 leader 会话可以终止成员** |

出参示例：

```json
{ "team_name": "refactor-team", "member_name": "researcher", "status": "terminated" }
```

出参字段：

| 字段 | 类型 | 必填 | 取值范围 | 含义 |
|---|---|:---:|---|---|
| `team_name` | string | 是 | 团队名 | 回显团队 |
| `member_name` | string | 是 | 成员名 | 回显被终止的成员 |
| `status` | string | 是 | `running` / `idle` / `shutdown_requested` / `terminated` | 与 `team.member.status.changed` 的 `member_status` 同域（`snake_case`）；收敛成功返回 `terminated` |

错误码：

| HTTP | `error.code` | `details.cause` | 触发条件 |
|:---:|---|---|---|
| 400 | `invalid_request` | `missing_field` | 团队名不是单段路径名等入参问题 |
| 401 | `unauthorized` | —（处理器级固定文案） | 缺宿主鉴别出的调用者身份 |
| 403 | `forbidden` | —（处理器级固定文案） | `Device` 身份：本路由无法按会话定域（见「鉴权」） |
| 404 | `not_found` | `team_not_found` / `member_not_found` | `teamName` 不存在；成员不在册 |
| 500 | `server_error` | `internal` / `runtime` / `archive` 等 | 档案已无 leader 会话、abort/dispose 失败、档案写入失败等。**不是 leader 的调用方在本路由上不可达**：handler 铸造的就是档案里的 leader |
| 503 | `service_unavailable` | `cancelled` 等 | 所属代次已退役 |

备注：

- 顺序固定：`abort(member_session)` → `dispose(member_session)` → `TaskRuntimePort::stop(task_id, CancelOrigin)` → 名册 / session-meta 指针 / 任务终态三处收敛 → emit `team.member.terminated`。存在待解绑任务时返回部分收尾状态，不宣称所有动作都已完成。
- 对已经完全停止的成员重复终止：按幂等返回同一 `{team_name, member_name, status}`，不返回 409。
- `abort` 是 Run 级：只中断活动 Run，不回收实例；实例回收必须显式 `dispose`。成员执行生命周期可以跨多个工作轮次（每次工作轮 = 一次 `run_agent` + `wait_submission`），工作轮结束只把成员置 `idle`，不结束执行生命周期。

#### 2.5 `team.sendMessage` —— 向成员发消息

| 属性 | 值 |
|---|---|
| API 名称 | 向成员发消息 |
| 契约 id | `team.sendMessage` |
| Method + Path | `POST /api/v2/team/{teamName}/messages` |
| 入参 | body `{ recipientName, message, senderName? }` |
| 出参 | `{ success, recipientName }`，其中 `success` 是 `LiteralBool<true>` |
| 调用方 | SDK 客户端 / TUI |
| 实现归属 | 插件 `src/http/team.rs::send_message`（`HttpRegistrar::register(ctx, Method::POST, TEAM_SEND_MESSAGE_PATH, handler)`）；调用方由团队档案反查 leader 铸造 |
| 备注 | 契约只支持**单发单个收件人**；没有"全体"广播，也没有 `summary` 必填要求（旧稿两项均已删除）。端口的归属校验接受"本团队 leader 会话"或"反查得到的团队身份属于本团队"；HTTP 处理器只有宿主鉴别出的人类身份，因此**铸造 leader 的 `CallerContext`**（不伪造空调用方） |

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

| HTTP | `error.code` | `details.cause` | 触发条件 |
|:---:|---|---|---|
| 400 | `invalid_request` | `missing_field` / 请求体错误 | `recipientName` 或 `message` 为空；`senderName` 不是单段路径名；请求体不是合法 JSON |
| 401 | `unauthorized` | —（处理器级固定文案） | 缺宿主鉴别出的调用者身份 |
| 403 | `forbidden` | —（处理器级固定文案） | `Device` 身份：本路由无法按会话定域（见「鉴权」） |
| 404 | `not_found` | `team_not_found` / `member_not_found` | `teamName` 不存在；收件人不在册 |
| 500 | `server_error` | `internal` / `archive` / `mailbox` 等 | 档案已无 leader 会话、调用方不是本团队（`may_message` 拒绝）、消息箱写入失败等。**归属校验本身不返回 403 的 `not_owner`**：handler 铸造的 leader 调用方本来就通过归属校验；403 只来自设备身份守卫 |
| 503 | `service_unavailable` | `cancelled` 等 | 所属代次已退役 |

备注：

- 写入路径：`Mailbox::append(team_name, recipient, sender, message)`，每 (发送者, 收件人) 一个文件、单写者，写入由 `FileStore::write_text` 保证原子替换。
- 投递成功 emit `team.inbox.message`（`team_name` / `recipient_name` / `sender_name` / `message_text` / `timestamp`）；事件全局作用域（载荷没有会话标识）。

#### 2.6 没有 REST 契约的团队操作

下面五个操作**不对外提供 REST**，只经模型面工具或 crate 内部端口（`AgentTeam`）调用：

| 操作 | 现有入口 | 为什么没有 REST |
|---|---|---|
| `create_team` | `TeamCreate` 工具（`ToolDefinition(name="TeamCreate")`（执行体在定义内） → `AgentTeam::create_team`） | 建团队绑定 leader 的当前会话与 cwd，本身就是一次工具调用；REST 契约没有 leader 会话参数，补参数等于改 `core-openapi` |
| `disband_team` | `TeamDelete` 工具 → `AgentTeam::disband_team` | 解散要逐成员收敛（最多等 10 秒、每 500 毫秒检查，仍有活跃成员则返回名单），是长动作；REST 契约没有进度/等待语义，同步返回会挂住连接 |
| `list_teams` | `AgentTeam::list_teams`（`GET /api/v2/team` 只投影摘要） | 界面只需要 `name`/`memberCount`/`runningCount`/`idleCount`；完整档案含允许路径、worktree、订阅、先出计划等内部字段，不对外 |
| `create_member` | `Agent` / `SendMessage` 工具带团队参数 → 执行绑定分流到 `AgentTeam::create_member` | 建成员绑定 leader 会话与 cwd，还要登记成员轮次任务；REST 契约没有 leader 会话参数 |
| `get_member_detail` | 内部 trait `AgentTeam::get_member_detail`（模型面查询） | `core-wire` 里没有成员明细 DTO；要对内暴露必须先补 `core-wire` 再补 `core-openapi`（**待落地**） |

模型面入口走 `ToolDefinition`（执行体在定义内），界面入口走 5 个 REST，两者共享同一个内部 `AgentTeam` 实现，不复制业务逻辑。

