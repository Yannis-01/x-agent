# Agent协同 · Agent Team 设计：SSE 事件与映射

> 本文是 [Agent协同 · Agent Team（团队）设计](../team.md) 的一部分，包含原设计文档的第 3.1.6.6 节的「3. SSE 事件设计」与「4. 与 SSE/HTTP 的对应关系」。各章内容原样保留，章节编号沿用拆分前的设计文档。

### 3. SSE 事件设计（13 类）

**实现状态（2026-12-09，已回退）**：团队 SSE 事件本轮**不对外发布**。13 类 `team.*` 的声明 crate
`crates/core/contracts/agent-coordination-events`、插件内的 `TeamEventSink` 发射出口，以及 bootstrap
的公开投影与目录登记（`service/agent_coordination_events.rs`、`public_events.rs` 的登记循环、
`startup.rs` 的接入行）都已随本轮回退移除，`NotificationScope::Process` 也回退成上游形状。协调能力
（建队、派生、投递、关闭、终止、解散）不依赖事件，行为不变。下面的词汇与字段设计保留，作为后续
迭代的输入：§3.1 的「发射点」是回退前的设计位置，**本轮没有任何一处仍在发射**，客户端不会收到
任何 `team.*` 事件。

通用约定：

- 所有事件结构都带 `#[serde(deny_unknown_fields)]`。
- 字段名 **snake_case**；**会话 ID 是唯一例外**：字段名是 `sessionID`（v1 出口兼容契约的历史写法），不得"顺手统一"成 `session_id`。
- 标 `required` 的字段在 schema 里必填、但可以省略（类型是 `Option<T>` + `present` 标注）——客户端必须能接受"缺这个键"。
- 事件名不能统一分隔符：`team.permission_request` 用**下划线**，`team.sandbox.permission.request` 用**点号**，照抄。

#### 3.1 事件总览与发射点

| 事件 | 发射点（回退前设计） | 公开投影（本轮不发布） | 目录可见性（回退前设计） |
|---|---|:---:|---|
| `team.member.status.changed` | 回退前：`LifecycleLayer::spawn_member`（`running`）、`LifecycleLayer::finish`（`idle`）、`ShutdownCoordinator::request_shutdown`（`shutdown_requested`） | — | Workspace |
| `team.member.mode.changed` | 回退前：`TeamCoordinator::set_member_modes_as` 原子提交后逐项 | — | Workspace |
| `team.member.terminated` | 回退前：`ShutdownCoordinator::terminate` 名册收敛后；`TeamCoordinator::disband_team_as` 每成员各一条 | — | Workspace |
| `team.deleted` | 回退前：`TeamCoordinator::disband_team_as` 整目录与会话指针删除之后 | — | Process |
| `team.inbox.message` | 回退前：`TeamCoordinator::send_message_as` 邮箱写入确认后 | — | Process |
| `team.sandbox.permission.request` | 待上游能力（沙箱拦截） | — | Workspace |
| `team.sandbox.permission.response` | 待上游能力 | — | Workspace |
| `team.permission_request` | 待上游能力（审批链） | — | Process |
| `team.permission_response` | 待上游能力 | — | Process |
| `team.plan_approval_request` | 待上游能力（计划审批） | — | Process |
| `team.plan_approval_response` | 待上游能力 | — | Process |
| `team.permission_update` | 待上游能力（"始终允许"规则） | — | Process |
| `team.mode_set_request` | 待上游能力 | — | Process |

**唯一发射出口（已回退）**：回退前插件内只有 `src/events.rs::TeamEventSink` 调 `ctx.emit`，各层
只持有它的克隆；该模块本轮已删除，插件内没有任何 `team.*` 的 `ctx.emit`。发射失败只记 WARN、不回滚
业务（先落事实、再发事件）的口径保留在未来的迭代约定里。

**作用域（回退前的目录设计，本轮不生效）**：公开事件目录按事件类型固定可见性。带 `sessionID` 的
状态/模式/终止（以及沙箱权限请求/响应）登记为 `Workspace`，只按会话已有的 Scope 绑定发布；缺少会话
标识时**丢弃**，不降级成进程事件（同一类型不能有两种可见性）。`team.inbox.message` 与
`team.deleted` 登记为 `Process`，进入全局流。`team.deleted` 的载荷**确实**带可选的 `sessionID`
（契约类型如此），只是回退前的发射点填的是缺省值。本轮这些登记已从公开事件目录移除，因此不存在
任何 `team.*` 的可见性条目。

#### 3.2 事件 properties 字段定义

**—— 成员类（4 类）——**

`team.member.mode.changed`：

| 字段 | 类型 | 必填 | 含义 |
|---|---|:---:|---|
| `sessionID` | `Option<String>` | required（可缺省） | 会话 ID（驼峰例外） |
| `team_name` | `String` | 是 | 团队名 |
| `member_name` | `String` | 是 | 成员名 |
| `member_agent_id` | `Option<String>` | required（可缺省） | 成员 agent id |
| `previous_mode` | `Option<String>` | required（可缺省） | 变更前档位（无历史时缺省，结构上没有"旧值=空串"的写法） |
| `current_mode` | `String` | 是 | 变更后档位 |
| `changed_by` | `String` | 是 | 变更发起方 |

`team.member.status.changed`：

| 字段 | 类型 | 必填 | 含义 |
|---|---|:---:|---|
| `sessionID` | `Option<String>` | required（可缺省） | 会话 ID |
| `team_name` | `String` | 是 | 团队名 |
| `member_name` | `String` | 是 | 成员名 |
| `member_status` | `enum {running, idle, shutdown_requested}` | 是 | 变更后的成员状态（**只有一档状态字段，没有变更前后双字段**） |
| `member_agent_id` | `Option<String>` | required（可缺省） | 成员 agent id |

`team.member.terminated`：

| 字段 | 类型 | 必填 | 含义 |
|---|---|:---:|---|
| `sessionID` | `Option<String>` | required（可缺省） | 会话 ID |
| `team_name` | `String` | 是 | 团队名 |
| `member_name` | `String` | 是 | 成员名 |
| `reason` | `String` | 是 | 退出原因；契约只声明自由字符串，取值约定属实现约定（**待落地**） |

`team.deleted`：

| 字段 | 类型 | 必填 | 含义 |
|---|---|:---:|---|
| `sessionID` | `Option<String>` | required（可缺省） | 会话 ID |
| `team_name` | `Option<String>` | required（可缺省） | 团队名（解散后已无档案，故可缺省） |

**—— 协作类（7 类）——**

`team.inbox.message`：

| 字段 | 类型 | 必填 | 含义 |
|---|---|:---:|---|
| `team_name` | `String` | 是 | 团队名 |
| `recipient_name` | `String` | 是 | 收件人 |
| `sender_name` | `String` | 是 | 发送者 |
| `message_text` | `String` | 是 | 消息正文 |
| `timestamp` | `String` | 是 | 时间戳（字符串，不是数值） |

`team.permission_request`：

| 字段 | 类型 | 必填 | 含义 |
|---|---|:---:|---|
| `team_name` | `String` | 是 | 团队名 |
| `agent_id` | `String` | 是 | 发起询问的成员 agent id |
| `request_id` | `String` | 是 | 审批请求 id（与 `permission.asked` 的 `requestID` 对应） |
| `tool_name` | `String` | 是 | 工具名 |
| `tool_use_id` | `String` | 是 | 工具调用 id |
| `worker_name` | `Option<String>` | required（可缺省） | 成员名 |
| `worker_color` | `Option<String>` | required（可缺省） | 成员识别色 |
| `description` | `Option<String>` | required（可缺省） | 询问说明 |
| `input` | `Option<Map<String, Value>>` | required（可缺省） | 工具入参 |

`team.permission_response`：

| 字段 | 类型 | 必填 | 含义 |
|---|---|:---:|---|
| `team_name` | `String` | 是 | 团队名 |
| `agent_id` | `String` | 是 | 被答复的成员 agent id |
| `request_id` | `String` | 是 | 审批请求 id |
| `decision` | `String` | 是 | 答复结果（与 `ReplyChoice::{Once, Always, Reject}` 对应，取值映射**待落地**） |

`team.plan_approval_request`：

| 字段 | 类型 | 必填 | 含义 |
|---|---|:---:|---|
| `team_name` | `String` | 是 | 团队名 |
| `from` | `String` | 是 | 发起方（字段名就是 `from`） |
| `request_id` | `String` | 是 | 计划审批请求 id |
| `plan_content` | `String` | 是 | 计划内容 |

`team.plan_approval_response`：

| 字段 | 类型 | 必填 | 含义 |
|---|---|:---:|---|
| `team_name` | `String` | 是 | 团队名 |
| `from` | `String` | 是 | 发起方 |
| `request_id` | `String` | 是 | 计划审批请求 id |
| `approved` | `bool` | 是 | 是否批准 |

`team.permission_update`：

| 字段 | 类型 | 必填 | 含义 |
|---|---|:---:|---|
| `team_name` | `String` | 是 | 团队名 |
| `tool_name` | `String` | 是 | 规则作用的工具名 |
| `rules` | `Map<String, Value>` | 是 | 规则内容（**对象，不是数组**） |
| `behavior` | `String` | 是 | 规则行为 |

`team.mode_set_request`：

| 字段 | 类型 | 必填 | 含义 |
|---|---|:---:|---|
| `team_name` | `String` | 是 | 团队名 |
| `mode` | `String` | 是 | 请求切换到的档位（六档之一） |

**—— 执行环境类（2 类）——**

`team.sandbox.permission.request`：

| 字段 | 类型 | 必填 | 含义 |
|---|---|:---:|---|
| `request_id` | `String` | 是 | 询问 id |
| `worker_id` | `String` | 是 | 成员 id（字段名是 `worker_id`，不是 `agent_id`） |
| `worker_name` | `String` | 是 | 成员名（**必填，非 Option**） |
| `worker_color` | `Option<String>` | required（可缺省） | 成员识别色 |
| `host` | `String` | 是 | 请求访问的主机 |
| `sessionID` | `String` | 是 | 会话 ID（此处**必填**，与其它事件的 `Option` 不同） |
| `created_at` | `f64` | 是 | 创建时间（数值，不是字符串） |

`team.sandbox.permission.response`：

| 字段 | 类型 | 必填 | 含义 |
|---|---|:---:|---|
| `request_id` | `String` | 是 | 询问 id |
| `host` | `String` | 是 | 主机 |
| `allow` | `bool` | 是 | 是否允许（字段名是 `allow`） |
| `sessionID` | `String` | 是 | 会话 ID（必填） |
| `timestamp` | `String` | 是 | 时间戳（字符串） |

#### 3.3 落地清单（本轮回退）

**① 公开投影已移除**：`bootstrap/src/service/agent_coordination_events.rs`、
`agent_coordination_event_mappings()` 与 `service/startup.rs::mount_sse_event_bus` 的
`mappings.extend(...)` 接入行都已删除，公开事件目录不再登记任何 `team.*`。因此团队事件不进入
SSE，也不进入持久事件流。

**② 事件目录登记已移除**：`bootstrap/src/service/public_events.rs::catalog` 不再遍历团队可见性表，
下面这张表是回退前的设计口径，保留作为后续迭代的输入：

| 可见性 | 事件 | 回退前的投递路径 |
|---|---|---|
| `Workspace` | `team.member.status.changed`、`team.member.mode.changed`、`team.member.terminated`、`team.sandbox.permission.request`、`team.sandbox.permission.response` | 会话 Scope 绑定 → `accept_sync(Some(workspace), …)` |
| `Process` | `team.inbox.message`、`team.deleted`、`team.permission_request`、`team.permission_response`、`team.plan_approval_request`、`team.plan_approval_response`、`team.permission_update`、`team.mode_set_request` | 进程 Scope 绑定 → `accept_sync(None, …)`，进入全局流 |

**③ 发射路径已随 sink 一起删除**：插件不再有 `TeamEventSink`（`src/events.rs` 已删除），也没有
任何 `ctx.emit::<TeamEventXxx>()`。回退后不存在新事件总线 trait 的接入，也不由业务插件直接拼接
`EventAppendInput`——`SseEventBusService` 仍归接口层，业务插件不发团队事件。

**④ 旧机制的历史说明**：上游重写总线时删除了 `sse_event_bus/mapping.rs` 与
`GLOBAL_EVENT_TYPES: [&str; 38]` 白名单；本分支此前同步删除
`bootstrap/src/events/agent_coordination.rs`、其单元测试与路由测试里的 38 项镜像断言。本轮把团队
事件整体回退后，会话级团队事件不再出现在 workspace 流中，也不会进入全局流。

回退后不再有可见性表，也没有 `TEAM_EVENT_NAMES` 对齐断言（`tests/unit/service/agent_coordination_events.rs`
已删除）。将来重新接入时，需要同时恢复声明 crate、发射出口、公开投影与目录登记，并让这四处的
事件集合互相对齐。

#### 3.4 事件通用约束

- **先落事实再发事件**：先写 session-meta / 团队档案 / 消息箱，成功后再 emit；同一状态变化只发一次。事件发布失败只记日志，不阻塞主流程。
- **事件丢失靠查询恢复**：界面用 `GET /api/v2/team` 重建团队总览；成员明细没有 REST（见 §2.6），需要补 `core-wire` 才能完整恢复（**待落地**）。
- **新增字段是破坏性变更**：所有事件结构带 `#[serde(deny_unknown_fields)]`，多一个未知字段即解码失败。因此**不能**写"旧客户端忽略未知字段"——加字段、删字段、改类型都必须走版本化（新增事件名，例如 `team.member.mode.changed.v2`，或与 `core-wire` + SDK 同批升版并在公开事件目录同时登记新旧两条）。
- 事件名与字段名不得重命名；`sessionID` 的驼峰例外、`team.permission_request` 的下划线、`team.sandbox.permission.request` 的点号都必须照抄。
- 标 `required` 的可缺省字段必须用"键缺失"表达，不能写 `null`。

### 4. 与 SSE/HTTP 的对应关系

原独立控制通道小节整体删除。团队没有独立控制面：模型面控制走工具（`ToolDefinition`，执行体在定义内），宿主/界面控制走 §2 的 5 个 REST，状态推送走 §3 的 13 类事件。原控制能力与 v2 入口的对应关系如下：

| 原能力 | 现在的控制入口 | 对应事件 | 说明 |
|---|---|---|---|
| 发起/查询权限询问 | 审批侧 `permission.asked` + `POST /api/v{1,2}/permission/{requestID}/reply`（团队不复制这条链路） | `team.permission_request` / `team.permission_response` | `ApprovalBridge` 只填身份（`ToolExecuteAskAgent { id, name, color }`）并桥接答复；判定在 `tool.execute.before` 与 `permission-approval` |
| 设定成员权限模式 | `PUT /api/v2/team/{teamName}/members/modes` | `team.member.mode.changed` | 落 `SessionPermissionModeSwitchService` + session-meta |
| 请求成员协商退出 | `POST /api/v2/team/{teamName}/members/{memberName}/shutdown` | `team.member.status.changed` | 出参只有 `{team_name, member_name, status}` |
| 强制终止成员 | `DELETE /api/v2/team/{teamName}/members/{memberName}` | `team.member.terminated` | 出参同为 `{team_name, member_name, status}` |
| 向成员发消息 | `POST /api/v2/team/{teamName}/messages` | `team.inbox.message` | 旧稿的"是否投递成功 + 实际投递目标"两字段出参、`summary` 必填要求、"全体"广播都不在契约里；出参固定 `{success: true, recipientName}` |

结论：

- **没有独立控制通道**：任何控制都必须落在 HTTP 路由（插件用 `HttpRegistrar::register` 注册）或模型面工具上，否则第三方（SDK/TUI/其他宿主）无法调用。
- 团队自身的状态变化仍以 Cordis 事件为设计出口，但**本轮团队 SSE 事件已回退**：公开事件目录登记与
  公开投影都不在代码里（见 §3.3），客户端只能通过 §2 的 REST 查询当前状态。

---

