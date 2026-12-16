# Agent协同 · Agent Team 设计：SSE 事件与映射

> 本文是 [Agent协同 · Agent Team（团队）设计](../team.md) 的一部分，包含原设计文档的第 3.1.6.6 节的「3. SSE 事件设计」与「4. 与 SSE/HTTP 的对应关系」。各章内容原样保留，章节编号沿用拆分前的设计文档。

### 3. SSE 事件设计（13 类）

**实现状态（2026-12-15）**：13 类 `team.*` 的**事件声明**在
`crates/core/contracts/agent-coordination-contracts/src/team/events.rs`（载荷直接复用
`core-wire::events::team` 的信封与 `properties`），其中 **5 类已真实发射并登记进公开事件目录**：
成员状态变化、成员档位变化、成员终止、收件箱消息、团队删除。发射出口只有一个：插件内的
`team::events::TeamEventSink`；公开投影是插件自己的 `src/plugin/public_events.rs`（激活时经
`PublicEventMappingService::register` 登记，登记同时写入事件目录），bootstrap 不再持有任何团队映射。

其余 **8 类只声明、未发射**（`team.permission_request` / `team.permission_response` /
`team.permission_update` / `team.mode_set_request` / 计划审批 2 类 / 沙箱权限 2 类）：它们缺的是
**事实来源**而不是接线，逐类原因见 §3.3。发射点落地之前它们不进公开事件目录——目录只列客户端真会
收到的类型，登记一条永远不会到达的帧只会让订阅方白等。协调能力本身不依赖事件，行为不变。

通用约定：

- 所有事件结构都带 `#[serde(deny_unknown_fields)]`。
- 字段名 **snake_case**；**会话 ID 是唯一例外**：字段名是 `sessionID`（v1 出口兼容契约的历史写法），不得"顺手统一"成 `session_id`。
- 标 `required` 的字段在 schema 里必填、但可以省略（类型是 `Option<T>` + `present` 标注）——客户端必须能接受"缺这个键"。
- 事件名不能统一分隔符：`team.permission_request` 用**下划线**，`team.sandbox.permission.request` 用**点号**，照抄。

#### 3.1 事件总览与发射点

| 事件 | 状态 | 发射点（当前实现） | 目录可见性 |
|---|---|:---:|---|
| `team.member.status.changed` | ✅ | `LifecycleLayer::spawn_member`（`running`）、`LifecycleLayer::finish`（`idle`）、`ShutdownCoordinator::request_shutdown`（`shutdown_requested`） | Workspace |
| `team.member.mode.changed` | ✅ | `TeamCoordinator::set_member_modes_as` 名册写成功之后逐项 | Workspace |
| `team.member.terminated` | ✅ | `ShutdownCoordinator::terminate_with_reason` 名册收敛之后（解散走同一路径，`reason` 取 `disbanded`） | Workspace |
| `team.deleted` | ✅ | `TeamCoordinator::disband_team_as` 整目录与会话指针删除之后 | Process |
| `team.inbox.message` | ✅ | `TeamCoordinator::send_message_as` 邮箱写入确认之后 | Process |
| `team.permission_request` | TODO | 事实源在 `permission-approval` 的 `permission.asked`；团队视角需旁听上游事件，本轮不做 | — |
| `team.permission_response` | TODO | 同上，事实源是 `permission.replied`；到期/取消没有 `reply`，无可派发取值 | — |
| `team.permission_update` | TODO | 上游 `permission.rules_updated` 是 `allow/deny/ask` 三张表，与契约的 `tool_name + rules + behavior` 不是一一对应，拆分语义待定 | — |
| `team.mode_set_request` | TODO | 契约里有 `StructuredMessage::ModeSetRequest`，但全仓没有生产者 | — |
| `team.plan_approval_request` | TODO | 计划审批能力尚不存在 | — |
| `team.plan_approval_response` | TODO | 同上 | — |
| `team.sandbox.permission.request` | TODO | 沙箱权限拦截能力尚不存在 | — |
| `team.sandbox.permission.response` | TODO | 同上 | — |

**唯一发射出口**：5 类事件都只经插件内的 `team::events::TeamEventSink` 调 `ctx.emit`，协调器各层
（生命周期层、关闭协调器、团队协调器）只持有它的克隆——"插件内只有一个发射模块"是结构性的，而不是
约定。发射失败只记一条固定 WARN、不回滚业务（先落事实、再发事件）；没有 Cordis 上下文的单元测试
装配用 `TeamEventSink::disabled()`，不需要为"测试里没有 `ctx`"写第二条代码路径。

**作用域**：可见性按事件类型固定，一次登记只用一个取值；传输适配器发布时还要求 scope 与可见性自洽，
所以"按载荷决定发哪条流"做不到、也不该做。带会话作用的 3 类（状态、档位、终止）登记为 `Workspace`
并把 `sessionID` 填成 **leader 会话**；缺少会话标识时**丢弃**，不降级成进程事件（同一类型不能有两种
可见性）。`team.inbox.message` 与 `team.deleted` 登记为 `Process`，进入全局流：前者的载荷本来没有
会话标识，后者的 `sessionID` 是可选字段，但删除之后不再依赖 leader 会话，因此保持缺省。

**与"团队自己发事件、自己订阅"的边界**：本插件**不订阅**自己发的事件。事件唯一的消费者是公开投影
（`src/plugin/public_events.rs`），它把事件摊平成 SSE 通知；唤醒 leader、推进轮次这类编排仍走端口
调用，不经事件回流。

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

#### 3.3 落地清单（当前实现）

**① 事件声明**：`crates/core/contracts/agent-coordination-contracts/src/team/events.rs` 声明 13 个
`Event` 类型，载荷统一是**领域信封 + wire 属性**：`Args = core_domain_events::EventEnvelope<EventTeamXxxProperties>`
（外层 `uuid`/`type`/`timestamp`/`source`/`session_id` 与业务数据分开，与 agent-runtime、permission-approval、
mcp 的口径一致），属性体直接复用 `core-wire::events::team` 的 `Properties`。`TEAM_EVENT_NAMES` 是 13 类的
镜像表，`LIVE_TEAM_EVENT_NAMES` 是其中已发射的 5 类。事件名、wire 枚举取值与镜像表三处的对齐由该 crate 的
`tests/team_events.rs` 兜底（漂移即失败）。

**② 发射出口**：`agent-coordination` 插件的 `src/team/events.rs::TeamEventSink` 是唯一出口；属性装配
（`*_properties`）与信封构造（`envelope()`）分开，前者可以在不启动 Cordis 的用例里逐字段校验，后者负责
UUIDv7 布局的标识、RFC 3339 毫秒时间与固定来源 `agent-coordination`。带会话的 3 类把 leader 会话写进
**信封锁的 `session_id`**（路由事实）并同步填 `properties.sessionID`（契约字段）；`inbox.message` 与
`deleted` 两者都缺省，因此走进程级全局流。发射点全部排在"事实已落盘"之后：名册写后重读确认、邮箱写入
确认、目录删除完成。退出原因取两个常量：`terminated`（显式强制终止）与 `disbanded`（团队解散级联终止）。

**③ 公开投影**：插件自己的 `src/plugin/public_events.rs` 登记 5 条映射（可见性见 §3.1）。载荷取信封里的
`properties` 体——传输适配器把载荷展开成帧里的 `properties`，客户端按 `core-wire` 的结构严格解码，把
领域信封整只塞进载荷会让客户端多出未知字段。会话路由优先取信封的 `session_id`，缺失时回退到
`properties.sessionID`，两者都没有则丢弃。

**④ 目录登记**：没有独立的目录表。映射登记时 `MappingRegistrar` 对每条映射的 `outputs()` 调
`register_catalog(event_type, visibility)`，目录因此自动等于"已登记映射的输出类型集合"。bootstrap 的
`public_events.rs::catalog_for` 只登记模型分片、工具进度与少数进程级类型，与团队事件无关。

**⑤ 尚未接入的 8 类**：缺口都在事实来源，不在接线。补齐时的顺序是"先有事实、再发事件、最后登记
映射"，并且仍然只经 `TeamEventSink` 一个出口（不要为某类事件新开 `ctx.emit` 调用点）：

| 事件 | 缺什么 | 补齐条件 |
|---|---|---|
| `team.permission_request` | 团队成员会话上的审批询问与团队身份的关联 | 订阅 `permission-approval` 的 `permission.asked`，用身份层反查该会话的成员身份；上游载荷没有 `description`，只能缺省 |
| `team.permission_response` | 同上，答复侧 | 订阅 `permission.replied`；到期/取消没有 `reply`，不发 |
| `team.permission_update` | 规则事件的形状与契约不对应 | 上游是 `allow/deny/ask_rules` 三张表，契约要 `tool_name + rules + behavior`；先定拆分语义 |
| `team.mode_set_request` | "成员请求切换档位"的生产者 | `StructuredMessage::ModeSetRequest` 已在契约里，但没有写入方 |
| `team.plan_approval_request` / `response` | 计划审批能力 | 上游能力落地后按同样两层接入 |
| `team.sandbox.permission.request` / `response` | 沙箱权限拦截能力 | 同上 |

**⑥ 历史说明**：上游重写总线时删除了 `sse_event_bus/mapping.rs` 与 `GLOBAL_EVENT_TYPES` 白名单，
团队事件的公开投影因此从组合根迁到插件自身；`bootstrap` 不再持有任何团队映射，也不存在"团队可见性
表"这种东西。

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
- 团队自身的状态变化仍以 Cordis 事件为出口：5 类已发射的 `team.*` 经插件内唯一出口
  `TeamEventSink` 发出、由插件自己的公开投影登记进 SSE（见 §3.1 与 §3.3）；另外 8 类在事实来源落地
  之前不发射、也不进目录，客户端对这部分状态仍只能通过 §2 的 REST 查询。

---

