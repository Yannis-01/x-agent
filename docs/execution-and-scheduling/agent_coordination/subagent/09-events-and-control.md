# Agent协同 · 子代理设计：SSE 事件与 Control 通道

> 本文是 [Agent协同 · 子代理（Subagent）设计](../subagent.md) 的一部分，包含原设计文档的第 3.1.6.6 节的「3. SSE 事件设计」与「4. Control 通道设计」。各章内容原样保留，章节编号沿用拆分前的设计文档。

### 3. SSE 事件设计（5 类）

> **实现状态（2026-12-09）**：5 类事件都已有发射方。`task.*` 四类由**任务注册表**
> （`codeagent-plugin-task-jobs`，`src/plugin/jobs/events.rs`）声明并发射，bootstrap 的
> `service/startup.rs::task_event_mappings` 已注册 4 条映射（按会话目录决定作用域；
> `task.subagent_idle` 另带 `parentSessionID`）。`message.part.delta/updated` 由 agent_runtime 发布
> （`agent-runtime-events`），bootstrap 已映射。协同插件**不**声明、不发射任何 `task.*`。
>
> **`task.progress` 的生产调用方（2026-12-14）**：协同层不驱动子代理的 Loop，因此“每轮调
> `progress`”由观察运行时事件实现——`subagent/execution/task/progress.rs::SubagentProgress` 在装配期挂两个全局
> 监听器：`agent-runtime/loop.tool_call_completed` 记下本轮最近工具，`agent-runtime/loop.stage` 的
> `TurnEnd` 在本轮调用过工具时调用一次 `TaskRuntimePort::progress`（`round` 每轮加一）。表项由执行层
> 在 `run_agent` 之前写入、由在途 activation 表在收场时删除，因此终态之后的迟到事件不会产生进度。
> 三种子代理形态（同步前台、后台、继承型）都跟踪——同步前台由执行层自己在等待返回后删除表项；
> 团队成员轮次不跟踪（团队口径本轮不上报轮内进度）。
>
> **团队事件已接入（5/13）**：13 类 `team.*` 在 `agent-coordination-contracts::team::events` 声明，其中
> 5 类经插件内唯一出口 `TeamEventSink` 发射并由插件自己的公开投影登记进 SSE；其余 8 类缺事实来源，
> 未发射、未登记。逐类状态与接入条件见 [团队 SSE 事件与映射](../team/13-events-and-sse.md)。
> §3.2 的字段表是设计期草案，**权威定义是 `core-wire` 的 `events/task`**；已知差异：
> `task.started` 必填 `description`、无 `agentId/isRecovery`；`task.progress` 的 `usage` 是 map、
> 字段是 `last_tool_name`；`task.notification` 必填 `output_file/summary`、状态是
> `completed/failed/stopped`、字段是 `cancelled`；`message.part.delta` 是 `messageID/partID/field/delta`。

#### 3.1 事件总览

| 事件 | 功能说明 | 触发时机 | 不触发 | 实现归属 |
|---|---|---|---|---|
| task.started（任务开始） | 任务注册成功后发布，标记任务开始并关联父会话 | 任务注册成功；恢复后重新注册；后台和继承型发布（同步不登记任务，不发布） | 运行中重复注册；注册或前置校验失败 | **Task 插件**发布（`TaskRuntimePort::register` 受理后） |
| task.progress（任务进度） | 任务运行中发布，汇报工具调用、用量和当前进度 | 完成一次工具调用轮次；产生新的用量或最近工具信息 | 无新工具轮次或进度变化；任务已进入终态 | **Task 插件**发布（执行层每轮调 `TaskRuntimePort::progress`；协同层由 `subagent/execution/task/progress.rs` 观察 `loop.stage` 的 `TurnEnd` 与 `loop.tool_call_completed` 驱动） |
| task.notification（任务通知） | 任务进入终态后发布，携带摘要和输出位置 | 完成、失败、被终止、回退放弃、恢复后再次进入终态 | 仍在运行；同一任务已发布终态；任务未注册 | **Task 插件**发布（执行层终态调 `TaskRuntimePort::finish`） |
| task.subagent_idle（子代理空闲） | 所有直接子代理都不再运行时发布 | 最后一个直接子代理完成、失败或终止；运行计数从大于零变为零 | 还有直接子代理在运行；只有未计入后台计数的同步前台子代理 | **Task 插件发布**（并发计数归零时，见 §3.1.6.12）；本模块不发射 |
| message.part.delta（消息片段增量） | 子代理模型输出文本或思考增量时发布 | 流式返回文本增量或思考增量 | 非流式返回；无文本或思考增量；工具结果整段返回；任务未运行或已终态 | **agent_runtime** 发布（驱动循环中流式输出增量） |

#### 3.2 事件 payload 字段定义

**task.started**——任务开始

| 字段 | 类型 | 必填 | 取值范围 | 含义 |
|------|------|:---:|---------|------|
| taskId | string | 是 | 任务编号 | 任务运行时分配的任务编号 |
| sessionId | string | 是 | 会话 ID | 关联的父会话标识 |
| agentId | string | 是 | 代理标识 | 子代理标识 |
| type | string | 是 | subagent/teammate | 任务类型（子代理/队友） |
| isRecovery | bool | 是 | true/false | 是否恢复（恢复后重新注册标记恢复，复用原编号） |

**task.progress**——任务进度

| 字段 | 类型 | 必填 | 取值范围 | 含义 |
|------|------|:---:|---------|------|
| taskId | string | 是 | 任务编号 | 关联的任务编号 |
| agentId | string | 是 | 代理标识 | 子代理标识 |
| usage | object | 是 | {inputTokens, outputTokens, totalTokens} | 当前用量（输入/输出/总 token 数） |
| lastTool | string | 否 | 工具名（如 Bash/Read/Write） | 最近一次调用的工具名（无新工具轮次时无此字段） |

**task.notification**——任务通知（终态）

| 字段 | 类型 | 必填 | 取值范围 | 含义 |
|------|------|:---:|---------|------|
| taskId | string | 是 | 任务编号 | 关联的任务编号 |
| agentId | string | 是 | 代理标识 | 子代理标识 |
| status | string | 是 | completed/failed/stopped | 终态状态（完成/失败/被终止）：与 `TaskTerminalStatus::{Completed,Failed,Stopped}` 一一对应 |
| summary | string | 否 | 自由文本 | 结果摘要（完成时携带，约 8000 字符上限） |
| output_file | string | 否 | 文件路径 | 输出位置（登记回执 `TaskRegistrationReceipt::output` 给出、由登记簿在启动闭包里创建，不是符号链接） |
| errorType | string | 否 | rate_limit/server_error/network/client_error/unknown | 失败原因类型（失败时携带，用于恢复候选识别） |
| isCancelled | bool | 否 | true/false | 是否用户终止（终止时携带 true，区分用户取消与系统清理） |

> **状态映射**：通知里的 `completed|failed|stopped` 来自任务登记簿的 `JobStatus`
> （`Completed`/`Failed`/`Terminated → stopped`）。领域端口 `TaskTerminalStatus` 只有
> `Completed`/`Failed` 两个取值——**终止不走 `finish`**，由 `TaskRuntimePort::stop` 表达。
> `SubagentStatus::Terminated` 因此对应的是 `stopped`，不要写成 `terminated`。
>
> **例外：不可停止的协调任务**。后台/继承型子代理与团队成员轮次登记时声明
> `Termination::Unsupported`（见下节“任务取消与协调任务”），登记簿没有可用的取消闭包。协同
> 插件自己的终止/删除路径在中断 Run 之后调用适配器的 `stop`，适配器把登记簿的
> `UnsupportedType` 翻译成一次 `finish(Failed)`（摘要固定 `terminated by caller`）：任务记录
> 因此离开 `Running`，但它没有 `stopped` 可写。派发记录与成员名册仍以 `Terminated` 为准，两个
> 台账的终态词汇不要混用。

**task.subagent_idle**——子代理空闲

| 字段 | 类型 | 必填 | 取值范围 | 含义 |
|------|------|:---:|---------|------|
| sessionId | string | 是 | 会话 ID | 会话标识 |

**message.part.delta**——消息片段增量

| 字段 | 类型 | 必填 | 取值范围 | 含义 |
|------|------|:---:|---------|------|
| taskId | string | 是 | 任务编号 | 关联的任务编号 |
| agentId | string | 是 | 代理标识 | 子代理标识 |
| text | string | 是 | 自由文本 | 增量文本内容 |
| isThinking | bool | 是 | true/false | 是否思考增量（true=思考增量，false=文本增量） |

#### 3.3 事件实现归属说明（已落地）

> **状态（2026-12-15）**：`task.*` 四类由任务注册表发射、`message.part.*` 由 agent_runtime
> 发射，两者都已在 bootstrap 有公开投影，会出现在 SSE。协同插件的 13 类 `team.*` 在
> `agent-coordination-contracts::team::events` 声明，其中 5 类由插件内唯一出口 `TeamEventSink`
> 发射、由插件自己的 `src/plugin/public_events.rs` 登记进 SSE；另外 8 类缺事实来源，未发射、未登记
> （逐类条件见 [团队 SSE 事件与映射](../team/13-events-and-sse.md)）。本节字段仍以 `core-wire` 为准
> （差异见 §3 顶部说明）。

| 事件 | 发射方 | 发布时机 | 当前是否会出现在 SSE |
|------|--------|---------|------|
| task.started | 任务注册表（`codeagent-plugin-task-jobs`，登记事务成功后 emit） | 登记任务后 | 是（`startup.rs::task_event_mappings`） |
| task.progress | 任务注册表（执行层上报 `progress` 后 emit） | 每轮工具调用后 | 是 |
| task.notification | 任务注册表（终态结算后 emit） | 终态 | 是 |
| task.subagent_idle | 任务注册表（并发计数归零） | 计数归零 | 是（载荷另带 `parentSessionID`） |
| message.part.delta / updated | agent_runtime（Loop 流式输出/内容块快照） | 运行时 | 是（已在 bootstrap 映射） |

**落地后的约束**：字段以 `core-wire` 为准；协同层不改写 `task.*` 的字段与状态取值
（`completed`/`failed`/`stopped`）；空闲语义只有 `task.subagent_idle` 一种，不另发。

**生产方属性**：登记簿把登记时的自定义属性原样展平进 `task.started` 与 `task.notification`
（`agent_type`、`parent_agent_id`；由工具发起的派发另带 `tool_use_id` / `task_type` / `turn_id`）。
这些事件类型都开着 `deny_unknown_fields`，而 `parent_agent_id` 只在 `core-wire` 的 `task.started`
上声明，因此 bootstrap 的公开投影按 `STARTED_ONLY_ATTRIBUTES`（`service/public_events.rs`）把它从
终态事件上剥掉；契约给 `task.notification` 补上该字段后，这张表与调用点一并删除。

#### 3.4 事件通用约束

- 事件由真实状态变化触发，先更新登记信息再推送；同一变化只发一次
- 事件丢失时界面可通过查询接口恢复
- 新增事件类型只能追加，不得改名
- 事件名、字段和枚举不可变；新增字段只能追加；旧客户端忽略未知字段，新客户端容忍缺失字段

### 4. Control 通道设计

| 方法 | 入参 | 出参 | 说明 |
|---|---|---|---|
| recoverSubagent | { sessionId, agentIds: string[] } | { attempts: RecoveryAttempt[], rejectedAgentIds: string[] } | 恢复子代理（等价于 POST `/api/v2/session/{sessionID}/subagent-recovery`）：对每个 agentId 用其子会话调用 `run_agent`，不再新登记任务 |
| terminateSubagent | { agentId } | { disposition: AbortDisposition, runId? } | 终止子代理：经任务表定位子会话后 `abort(subagent_session_id)`；彻底停止用 `dispose` |

#### 4.1 任务取消与协调任务

调度层的任务由运行时驱动，不是登记簿启动的进程。早期实现把协调任务声明成
`Termination::Unsupported`：通用取消接口如实返回 `UnsupportedType`（HTTP 409），停止只能走
协同插件自己的终止路径。这带来一个实际缺口——TUI 的后台面板走通用取消，因此对子代理永远
停不下来。

**取消融合已落地**：登记时给出取消钩子（`TaskRegistration` 的 `cancel: Option<CancelHook>`）
的任务，登记簿声明 `Termination::CancelClosure`。`stop` 的语义因此是：

1. `request_stop` 置 `Stopping`，重复请求返回 `AlreadyStopping`（幂等）；
2. **同步**调用生产方钩子——钩子自己 `spawn` 异步工作：`abort` 活动 Run、`dispose` 实例、
   把派发台账结算成 `Terminated`（摘要 `terminated by caller`）；
3. 登记簿随即把任务结算成 `Terminated` 并发出 `task.notification`：`status = stopped`、
   `cancelled = true`（仅 `StopCause::User`）。HTTP 因此返回 200 + `status: cancelled`。

由此得到两条都不说谎的路径：

- **通用任务取消**（`POST /api/v2/task/{taskId}/cancel`、`TaskStop` 工具）：任务真的被中断、
  两个台账都收场成 `Terminated`；
- **协同插件自己的终止/删除路径**（`Subagent::terminate`、团队成员终止与团队关闭/解散）保持
  原样：先认领终止，再调 `stop`。两条路会碰面，钩子进入时先读派发台账，记录已
  `terminating` 或已终态就直接返回，避免二次中断与重复结算。

钩子只做运行侧的事，**不写任务终态**：终态由登记簿在调用之后写，钩子再写会与它抢同一个终态。
后台、继承型与同步（前台）三种子代理形态都给钩子——前台任务与后台任务在登记事件、任务列表与
进度上报上一致，界面对它显示停止入口，停止后父回合等待的那次提交随之中断。**团队成员轮次**
不给钩子（由名册推进），仍登记为不可停止，停止走团队自己的终止/关闭路径。

---

