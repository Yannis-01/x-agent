# Agent协同 · Agent Team 设计：SSE 事件与映射

> 本文是 [Agent协同 · Agent Team（团队）设计](../team.md) 的一部分，包含原设计文档的第 3.1.6.6 节的「3. SSE 事件设计」与「4. 与 SSE/HTTP 的对应关系」。各章内容原样保留，章节编号沿用拆分前的设计文档。

### 3. SSE 事件设计（13 类）

**实现状态**：🟡 契约已在 `core-wire::events::team` 定义，⛔ 没有发射方、bootstrap 里没有 `EventMapping`；SSE 路由白名单只登记了其中 4 个。

通用约定：

- 所有事件结构都带 `#[serde(deny_unknown_fields)]`。
- 字段名 **snake_case**；**会话 ID 是唯一例外**：字段名是 `sessionID`（v1 出口兼容契约的历史写法），不得"顺手统一"成 `session_id`。
- 标 `required` 的字段在 schema 里必填、但可以省略（类型是 `Option<T>` + `present` 标注）——客户端必须能接受"缺这个键"。
- 事件名不能统一分隔符：`team.permission_request` 用**下划线**，`team.sandbox.permission.request` 用**点号**，照抄。

#### 3.1 事件总览与发射点

| 事件 | 应发射的团队动作（待落地） | `EventMapping` | SSE 白名单 |
|---|---|:---:|:---:|
| `team.member.mode.changed` | `set_member_modes` 按档案 `revision` 原子提交后（逐项）；成员初始档位上报 | ⛔ 无 | ✅ 已登记 |
| `team.member.status.changed` | 成员工作轮起止（`run_agent` 受理 / `wait_submission` 返回 → `idle`）、收到 `close_request`、回到运行态 | ⛔ 无 | ✅ 已登记 |
| `team.member.terminated` | `terminate_member` 收敛完成；`disband_team` 中逐个成员收敛后 | ⛔ 无 | ✅ 已登记 |
| `team.deleted` | `disband_team` 完成（目录与 session-meta 指针已删） | ⛔ 无 | ✅ 已登记 |
| `team.inbox.message` | `send_message` 投递成功（含 `close_request`、计划审批请求等结构化消息） | ⛔ 无 | ⛔ 缺 |
| `team.permission_request` | `ApprovalBridge::resolve_ask_identity` 成功、ask 建立时 | ⛔ 无 | ⛔ 缺 |
| `team.permission_response` | leader 答复落定（审批侧 `ReplyAsk` 生效） | ⛔ 无 | ⛔ 缺 |
| `team.plan_approval_request` | 计划模式成员提交计划 | ⛔ 无 | ⛔ 缺 |
| `team.plan_approval_response` | leader 批准/拒绝计划 | ⛔ 无 | ⛔ 缺 |
| `team.permission_update` | "始终允许"效果处理器（`settings_rule_grant` / `mode_grant`）应用后 | ⛔ 无 | ⛔ 缺 |
| `team.mode_set_request` | leader 下发切档请求（模型面/界面） | ⛔ 无 | ⛔ 缺 |
| `team.sandbox.permission.request` | 成员沙箱拦截非允许主机（该拦截能力**当前无实现**，⛔ 待落地） | ⛔ 无 | ⛔ 缺 |
| `team.sandbox.permission.response` | 答复沙箱主机询问（同上，⛔ 待落地） | ⛔ 无 | ⛔ 缺 |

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

#### 3.3 落地清单

**① 13 个 `EventMapping` 注册（bootstrap `startup.rs`）**：当前 **0 条**。每个事件需要一条映射，把 `PluginRunContext::emit::<E>()` 的载荷映射成 `ServerEvent`（事件名 + `properties` 原样，不改字段名、不改分隔符）。在补齐之前，即使插件 emit 了事件也到不了 SSE。

**② SSE 路由白名单补齐 9 个**：`sdk-integration` 的 `sse_event_bus/routing.rs` 里 `GLOBAL_EVENT_TYPES: [&str; 29]` 目前只登记 4 个 team 事件，缺 9 个：

| 序号 | 待补事件 | 现状 |
|:---:|---|---|
| 1 | `team.inbox.message` | ⛔ 未登记 |
| 2 | `team.permission_request` | ⛔ 未登记 |
| 3 | `team.permission_response` | ⛔ 未登记 |
| 4 | `team.plan_approval_request` | ⛔ 未登记 |
| 5 | `team.plan_approval_response` | ⛔ 未登记 |
| 6 | `team.permission_update` | ⛔ 未登记 |
| 7 | `team.mode_set_request` | ⛔ 未登记 |
| 8 | `team.sandbox.permission.request` | ⛔ 未登记 |
| 9 | `team.sandbox.permission.response` | ⛔ 未登记 |

补齐后数组长度是 `[&str; 38]`，定长数组的长度与上方注释（"20 个 v1 出口兼容全集"那段说明）必须同步改；漏改会编译失败，这一点反而保证了不会被悄悄漏掉。

#### 3.4 事件通用约束

- **先落事实再发事件**：先写 session-meta / 团队档案 / 消息箱，成功后再 emit；同一状态变化只发一次。事件发布失败只记日志，不阻塞主流程。
- **事件丢失靠查询恢复**：界面用 `GET /api/v2/team` 重建团队总览；成员明细没有 REST（见 §2.6），需要补 `core-wire` 才能完整恢复（**待落地**）。
- **新增字段是破坏性变更**：所有事件结构带 `#[serde(deny_unknown_fields)]`，多一个未知字段即解码失败。因此**不能**写"旧客户端忽略未知字段"——加字段、删字段、改类型都必须走版本化（新增事件名，例如 `team.member.mode.changed.v2`，或与 `core-wire` + SDK 同批升版并在 `GLOBAL_EVENT_TYPES` 同时登记新旧两条）。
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
- 团队自身的状态变化只通过 Cordis 事件表达，落 SSE 依赖 bootstrap 的 `EventMapping` 与 `sse_event_bus` 白名单两处同时就位（见 §3.3），缺一处即为 ⛔。

---

