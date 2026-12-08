# Agent协同 · 子代理设计：SSE 事件与 Control 通道

> 本文是 [Agent协同 · 子代理（Subagent）设计](../subagent.md) 的一部分，包含原设计文档的第 3.1.6.6 节的「3. SSE 事件设计」与「4. Control 通道设计」。各章内容原样保留，章节编号沿用拆分前的设计文档。

### 3. SSE 事件设计（5 类）

> **实现状态（A3：预留）**：本节 5 类事件中，只有 `message.part.delta/updated` 由 agent_runtime 真实发布；
> `task.*` 四类事件**没有发射方、没有 SSE 映射**，字段表（§3.2）是草案，落地时必须按
> `core-wire/src/events/task/mod.rs` 校正（已知差异：`task.started` 必填 `description`、无 `agentId/isRecovery`；
> `task.notification` 必填 `output_file/summary`、状态是 `completed/failed/stopped`、字段是 `cancelled`；
> `task.progress` 的 `usage` 是 map、字段是 `last_tool_name`；`message.part.delta` 是
> `messageID/partID/field/delta`，另有 `message.part.updated`）。

#### 3.1 事件总览

| 事件 | 功能说明 | 触发时机 | 不触发 | 实现归属 |
|---|---|---|---|---|
| task.started（任务开始） | 任务注册成功后发布，标记任务开始并关联父会话 | 任务注册成功；恢复后重新注册；后台和继承型发布（同步不登记任务，不发布） | 运行中重复注册；注册或前置校验失败 | **Task 插件**发布（`TaskRuntimePort::register` 受理后） |
| task.progress（任务进度） | 任务运行中发布，汇报工具调用、用量和当前进度 | 完成一次工具调用轮次；产生新的用量或最近工具信息 | 无新工具轮次或进度变化；任务已进入终态 | **Task 插件**发布（执行层每轮调 `TaskRuntimePort::progress`） |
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
| output_file | string | 否 | 文件路径 | 输出位置（`TaskRuntimePort::output_ref` 给出的引用，不是符号链接） |
| errorType | string | 否 | rate_limit/server_error/network/client_error/unknown | 失败原因类型（失败时携带，用于恢复候选识别） |
| isCancelled | bool | 否 | true/false | 是否用户终止（终止时携带 true，区分用户取消与系统清理） |

> **状态映射**：`SubagentStatus::Terminated` ↔ `TaskTerminalStatus::Stopped`（契约 `ports.rs` 的文档注明了这条对应）；
> `SubagentStatus::Completed/Failed` 分别对应 `TaskTerminalStatus::Completed/Failed`。通知里写的是
> `completed|failed|stopped`，不要写 `terminated`。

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

#### 3.3 事件实现归属说明（预留，未实现）

> **状态**：`task.*` 四类事件当前**没有发射方、没有 SSE 映射**；`message.part.*` 由 agent_runtime 发布
> （进程内事件名 `agent-runtime/message-part-delta|updated`），但字段以 `core-wire` 为准（见 §3.2 的草案说明）。

| 事件 | 计划发射方（预留接线） | 发布时机 | 当前是否会出现在 SSE |
|------|--------|---------|------|
| task.started | Task 插件（`TaskRuntimePort::register` 受理后） | 登记任务后 | 否（Task 未落地） |
| task.progress | 执行层每轮调 `TaskRuntimePort::progress`，由 Task 插件 emit | 每轮工具调用后 | 否 |
| task.notification | 执行层汇总终态调 `TaskRuntimePort::finish`，由 Task 插件 emit | 终态 | 否 |
| task.subagent_idle | **Task 插件**（并发计数归零） | 计数归零 | 否（建议改为填 `session.idle.runningSubagents`） |
| message.part.delta / updated | agent_runtime（Loop 流式输出/内容块快照） | 运行时 | 是（已在 bootstrap 映射） |

**落地时必须做的**：按 wire DTO 校正字段、在 bootstrap 补 4 个 `EventMapping`、统一空闲事件语义。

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

---

