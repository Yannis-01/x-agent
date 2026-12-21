# Agent Runtime 事件设计

> 状态：已实现，过渡期结束；对应分支 `feat/agent-runtime-events`；事件外层结构（3.1）的契约改动已合入契约仓 master。更新：2026-12-08。
> 
> 本文定义 agent-runtime 模块发布的全部进程内事件：事件分类、命名、载荷、发布约定，以及这些事件到 SSE 事件的映射方式。实现完成后，[Turn 和 Phase 的 6.3.1 节](agent-loop/03-turn-and-phases.md#631-助手消息开始事件与内容块事件)中的事件表以本文为准。

## 1. 目标与范围

本文的目标：

1. agent-runtime 的事件统一使用 `agent-runtime/` 前缀，名称表达运行时里发生的业务事实。
2. 事件分为 emit（通知）和 waterfall（拦截）两类，由类型名和返回值区分。
3. 事件载荷只使用运行时的领域类型，agent-runtime 不依赖 `core-wire`。
4. 同一件事实只由一个发布方通知。
5. 一轮里的三个业务阶段都有开始和结束事件，工具调用事件按调用标识区分。
6. 每个事件用统一的外层结构包装：标识、类型、时间、来源、业务载荷和元信息各占固定字段。

不在本文范围内：

- SSE 事件的名称和载荷。它们保持现状，由映射层从内部事件转换得到。
- agent-runtime 的 `v1` 实现。它不发布 Cordis 事件。
- `subscribe_state()` 返回的状态订阅通道、`LoopExtension` 的 trait 钩子。它们是进程内调用，不是事件。
- agent-runtime 监听的其他模块事件，例如上下文装配时的附件收集事件。

## 2. 设计原则

1. **事件表达业务事实。** 事件名说明运行时里发生了什么，不照搬对外协议的叫法。对外协议需要什么，由映射层决定。
2. **状态的拥有者负责通知。** Agent 和 Loop 的状态由实例状态机持有，状态变化只由实例发布。句柄和引擎不重复通知同一变化。
3. **载荷不依赖传输层。** 业务载荷与事件类型定义在一起，只引用领域类型，放在事件外层的 `properties` 里。运行时不在事件里放 wire 结构。
4. **通知与拦截分开。** 通知只告知事实，监听器的返回值不影响运行。拦截的返回值是运行的一部分。
5. **不为 SSE 增设内部事件。** SSE 需要而运行时没有单独产生的事实，由映射层从已有事件推导。

## 3. 命名规则

事件名格式为 `agent-runtime/<聚合>.<动作>`，动作使用 snake_case。

| 聚合      | 含义                                                 |
| ------- | -------------------------------------------------- |
| `agent` | Agent 实例：创建、执行、中止、结束、关闭，以及对外状态                     |
| `loop`  | 一次运行内的执行过程：Loop 的启动与中止、阶段推进，以及每一轮里的上下文组装、模型回复和工具调用 |

`loop` 里属于业务阶段的事件按阶段分组，名称里带阶段标识：

| 阶段标识               | 业务阶段         |
| ------------------ | ------------ |
| `context_assembly` | 上下文组装        |
| `llm`              | 模型请求与模型回复的产出 |
| `tool_call`        | 工具调用         |

类别由类型名后缀和 `Event::Output` 区分：

| 类别            | 类型名后缀       | `Output` | 监听器的作用              |
| ------------- | ----------- | -------- | ------------------- |
| emit（通知）      | `Event`     | `()`     | 只读取事实，返回值被忽略        |
| waterfall（拦截） | `Waterfall` | 决策值      | 可以修改载荷或做出决策，返回值写回运行 |

时态约定：进入一个持续中的状态用进行时，例如 `agent.disposing`、`agent.aborting`；已经完成的事实用过去式，例如 `agent.created`、`agent.completed`。

载荷里的标识字段约定：

- `agent.*` 的事件带实例身份 `identity`，与 Run 相关时另带 `run_id`。
- `loop.*` 的事件带 `session_id` 和 `run_id`，发生在某一轮内的事件另带 `turn_id`。例外是 `loop.started` 和 `loop.aborting`：它们由实例状态机发布，载荷与 `agent.*` 的生命周期事件相同。
- 工具调用事件另带 `call_id`，它是模型给出的工具调用标识。

### 3.1 事件外层结构

每个通知事件都由同一个外层结构包装，业务数据只出现在 `properties` 里：

```json
{
  "uuid": "0192f0a1-7c3b-7cc8-9d2e-5a4f1b0c8e21",
  "type": "agent-runtime/loop.tool_call_completed",
  "timestamp": "2026-12-08T02:48:00.407Z",
  "source": "agent-runtime",
  "session_id": "s",
  "properties": {
    "session_id": "s",
    "run_id": "runtime-1-i1-r1",
    "turn_id": "t1",
    "call_id": "call-1",
    "tool": "read",
    "input": {},
    "block": { "message_id": "msg-1", "part_id": "prt_0", "started_at_ms": 1796695670000 },
    "result": { "Completed": "ok" },
    "ended_at_ms": 1796695680407
  },
  "meta": { "tags": { "channel": "primary" } },
  "version": "v1"
}
```

| 字段 | 必选 | 说明 |
|---|---|---|
| `uuid` | 是 | 事件的唯一标识，由发布方在发布时生成。使用 UUID 的 36 位字符串格式，按时间有序；唯一性来自毫秒时间戳、进程号和进程内计数器，不依赖随机数，只保证同一台机器上不重复 |
| `type` | 是 | 事件类型，即第 4 节里的事件名 |
| `timestamp` | 是 | 事件产生的时间，RFC 3339 格式的 UTC 时间，精确到毫秒，由发布方填写 |
| `source` | 否 | 发布事件的插件。agent-runtime 发布的事件统一填 `agent-runtime` |
| `session_id` | 二选一 | 事件所属的会话。agent-runtime 的事件都属于一个会话，统一填写 |
| `workspace` | 二选一 | 事件所属的目录。agent-runtime 的事件不填，用不到时不输出 |
| `properties` | 是 | 业务载荷，即第 5 节定义的内容；标识、结果、文本等都放在这里 |
| `meta` | 否 | 元信息，不和业务字段混放。目前只有 `tags`（字符串键值对）；没有标签时整个 `meta` 不输出 |
| `version` | 是 | 外层结构和载荷的版本，目前为 `v1` |

约定：

- `uuid` 和 `timestamp` 由发布方在发布时生成；同一次发布里先生成外层，再交给事件总线。
- `session_id` 和 `workspace` 至少填一个；外层提供 `validate` 检查这条约束。
- 外层字段名固定，不随事件变化；不同事件的差别只体现在 `type` 和 `properties`。
- waterfall 不使用这个外层：它的入参是钩子数据，返回值参与运行，不是通知。
- 对外 SSE 事件的标识仍由事件总线分配，映射层只读取外层的 `properties`（需要时间时读取 `timestamp`），见第 7 节。

外层结构是所有插件共用的约束，定义在契约仓的 `core-domain-events` crate（`src/envelope.rs`）：泛型结构 `EventEnvelope<P>`，`P` 是该事件的业务载荷类型，标识、时间、版本和序列化规则都由它规定。agent-runtime 的每个通知事件的 `Args` 就是对应的 `EventEnvelope<P>`，发布时通过 `envelope(事件名, 会话标识, 业务载荷)` 生成外层并填入来源和会话。业务载荷里的 `session_id` 字段暂时保留，订阅方两种写法都能取到会话。

## 4. 事件清单

### 4.1 emit 通知

共 23 个。

**Agent 实例（10 个）**

| 事件名                                  | 类型                        | 业务含义                       | 发布时机                      |
| ------------------------------------ | ------------------------- | -------------------------- | ------------------------- |
| `agent-runtime/agent.created`        | `AgentCreatedEvent`       | Agent 实例已创建                | 实例构造完成时，此时还没有 Run         |
| `agent-runtime/agent.started`        | `AgentStartedEvent`       | Agent 开始执行一次受理的输入          | worker 取出输入并创建 Loop 句柄之后  |
| `agent-runtime/agent.asked` | `AgentAskedEvent` | 权限请求已发出，Agent 进入等待用户回复的状态 | 实例进入等待用户操作的状态时 |
| `agent-runtime/agent.replied` | `AgentRepliedEvent` | 待审批的请求已全部回复，Agent 恢复运行 | 实例从等待用户操作恢复运行时 |
| `agent-runtime/agent.aborting`       | `AgentAbortingEvent`      | Agent 受理了中止请求，正在停止         | 中止请求通过校验时；此时运行尚未结束        |
| `agent-runtime/agent.completed`      | `AgentCompletedEvent`     | Agent 这次执行结束，结果已确定         | 每次 Run 结算时，无论成功、停止、中断还是失败 |
| `agent-runtime/agent.disposing`      | `AgentDisposingEvent`     | Agent 进入关闭流程，不再受理新输入       | 关闭请求被受理时                  |
| `agent-runtime/agent.disposed`       | `AgentDisposedEvent`      | Agent 已关闭，worker 已退出       | 关闭流程排空完成时                 |
| `agent-runtime/agent.status_changed` | `AgentStatusChangedEvent` | Agent 的对外状态变了：空闲、忙碌或等待用户操作 | 对外状态发生变化时，包括没有状态机迁移的场景    |
| `agent-runtime/agent.loop_start`     | `AgentLoopStartEvent`     | 一次 Run 即将进入 Loop，载荷是实例上下文（含呈现快照） | worker 发布启动迁移后、调用 `LoopHandle::run()` 之前；以 parallel 分发 |

**Loop（3 个）**

| 事件名                           | 类型                  | 业务含义            | 发布时机                |
| ----------------------------- | ------------------- | --------------- | ------------------- |
| `agent-runtime/loop.started`  | `LoopStartedEvent`  | 这次运行的 Loop 开始执行 | 这次 Run 的 Loop 开始执行时 |
| `agent-runtime/loop.aborting` | `LoopAbortingEvent` | Loop 收到中止，正在中断  | 中止请求被受理且 Loop 正在运行时 |
| `agent-runtime/loop.stage`    | `LoopStageEvent`    | Loop 推进到一个执行阶段  | 每个阶段边界，见 6.2        |

**上下文组装（2 个）**

| 事件名                                             | 类型                              | 业务含义            | 发布时机                     |
| ----------------------------------------------- | ------------------------------- | --------------- | ------------------------ |
| `agent-runtime/loop.context_assembly_started`   | `ContextAssemblyStartedEvent`   | 这一轮开始组装模型请求的上下文 | 上下文组装的业务调用开始时            |
| `agent-runtime/loop.context_assembly_completed` | `ContextAssemblyCompletedEvent` | 这一轮的上下文组装结束     | 上下文组装的业务调用返回时，带组装结果或失败原因 |

**模型回复（4 个）**

| 事件名                                      | 类型                       | 业务含义                | 发布时机                                     |
| ---------------------------------------- | ------------------------ | ------------------- | ---------------------------------------- |
| `agent-runtime/loop.llm_reply_started`   | `LlmReplyStartedEvent`   | 模型开始回复，这条助手消息的标识已确定 | 模型响应开始时，每次尝试一次                           |
| `agent-runtime/loop.llm_reply_completed` | `LlmReplyCompletedEvent` | 这次模型回复结束            | 每次尝试结束时都发布，载荷说明是成功完成、被放弃还是失败             |
| `agent-runtime/loop.llm_block_received`  | `LlmBlockReceivedEvent`  | 收到一大块：某个内容块的完整状态 | 内容块的块开始分片或完成分片到达时，载荷是这个内容块此刻的完整状态；块开始时正文和推理块发空状态，工具调用块只在完成时发 |
| `agent-runtime/loop.llm_chunk_received`  | `LlmChunkReceivedEvent`  | 收到内容块的一小块增量         | 收到正文、推理或工具入参的增量分片时；同一个小块按顺序拼起来就是内容块的完整内容 |

**工具调用（2 个）**

| 事件名                                      | 类型                       | 业务含义       | 发布时机                     |
| ---------------------------------------- | ------------------------ | ---------- | ------------------------ |
| `agent-runtime/loop.tool_call_started`   | `ToolCallStartedEvent`   | 某一个工具调用开始执行，每个调用一条 | 运行时把这次调用交给工具运行时之前        |
| `agent-runtime/loop.tool_call_completed` | `ToolCallCompletedEvent` | 某一个工具调用结束，每个调用一条 | 这次调用有了结果时，包括没有开始执行就结束的调用 |

**排队区（2 个）**

| 事件名                            | 类型                   | 业务含义                       | 发布时机                                  |
| ------------------------------ | -------------------- | -------------------------- | ------------------------------------- |
| `agent-runtime/queue.snapshot` | `QueueSnapshotEvent` | 客户等待区的全量快照，按受理顺序排列 | State 在可见列表变化后发布 |
| `agent-runtime/queue.consumed` | `QueueConsumedEvent` | 已确认写入的排队输入或首次就绪的命令 | State 在对应快照之前登记；仅领取不发送 |

两条队列共用一份快照，`is_mute` 的任务通知不进入任何排队事件，客户端看到的只是用户可见的排队区。

`agent.completed` 的名称表示“结束”，不表示“成功”。是否成功由载荷里的 `outcome` 字段说明。

`agent.aborting` 和 `loop.aborting` 表示中止已被受理，运行此时还在停止过程中。运行真正结束由 `agent.completed` 报告。

工具调用事件按调用发布：每个工具调用各有一条 `tool_call_started` 和一条 `tool_call_completed`，不是一个 Turn 只发一次。模型在一轮里发起几个调用，就有几组事件，订阅方用 `call_id` 区分。Turn 级别只有 `loop.stage` 的工具执行阶段事件，每轮一条 `Before` 和一条 `After`，说明这一阶段是否执行；单个调用的开始和结果只由工具调用事件承载。

### 4.2 waterfall

共 3 个。

| 事件名                               | 类型                          | 入参 → 返回                | 触发时机                          |
| --------------------------------- | --------------------------- | ---------------------- | ----------------------------- |
| `agent-runtime/loop.lifecycle`    | `LoopLifecycleWaterfall`    | 生命周期钩子 → `LoopPayload` | Loop 开始前、每轮开始前、每轮结束后、Loop 结束前 |
| `agent-runtime/loop.phase`        | `LoopPhaseWaterfall`        | 阶段钩子 → `LoopPayload`   | 每个业务阶段的前置链和后置链                |
| `agent-runtime/loop.continuation` | `LoopContinuationWaterfall` | 轮次摘要 → `Continuation`  | 轮次结算后，本轮出错或模型没有工具调用时询问是否开启下一轮 |

waterfall 的名称是名词，表示一个挂载点；通知的名称是动词短语，表示发生的事实。

### 4.4 迁移对照

| 现有事件                                        | 变更          | 新事件                                                               |
| ------------------------------------------- | ----------- | ----------------------------------------------------------------- |
| `agent/created`                             | 改名          | `agent.created`                                                   |
| `agent/started`                             | 改名          | `agent.started`                                                   |
| `agent/asked` | 改名 | `agent.asked` |
| `agent/replied` | 改名 | `agent.replied` |
| `agent/aborted`                             | 改名          | `agent.aborting`                                                  |
| `agent/disposing`                           | 改名          | `agent.disposing`                                                 |
| `agent/disposed`                            | 改名          | `agent.disposed`                                                  |
| `loop/started`                              | 改名          | `loop.started`                                                    |
| `loop/aborted`                              | 改名          | `loop.aborting`                                                   |
| `loop/finished`                             | 已删除，事实并入     | `agent.completed`                                                 |
| `session.state_changed`                     | 改名，载荷改为领域类型 | `agent.status_changed`                                            |
| `session.completed`                         | 已删除，合并为      | `agent.completed`                                                 |
| `session.error`                             | 已删除，合并为      | `agent.completed`                                                 |
| `session.idle`                              | 已删除，由映射层推导   | 无                                                                 |
| `agent-runtime/loop-status`                 | 已删除          | 无                                                                 |
| `agent-runtime/loop-stage`                  | 改名          | `loop.stage`                                                      |
| `agent-runtime/assistant-message-started`   | 改名          | `loop.llm_reply_started`                                          |
| `agent-runtime/assistant-message-failed`    | 改名，成功结束时也发布 | `loop.llm_reply_completed`                                        |
| `agent-runtime/message-part-updated`        | 改名，载荷改为领域类型 | `loop.llm_block_received`                                         |
| `agent-runtime/message-part-delta`          | 改名，载荷改为领域类型 | `loop.llm_chunk_received`                                         |
| `agent-runtime/loop-lifecycle-waterfall`    | 改名          | `loop.lifecycle`                                                  |
| `agent-runtime/loop-phase-waterfall`        | 改名          | `loop.phase`                                                      |
| `agent-runtime/loop-continuation-waterfall` | 改名          | `loop.continuation`                                               |
| 无                                           | 新增          | `loop.context_assembly_started`、`loop.context_assembly_completed` |
| 无                                           | 新增          | `loop.tool_call_started`、`loop.tool_call_completed`               |

合并和调整的依据：

- **`loop/finished` 并入 `agent.completed`。** 每次 Run 结算时，`loop/finished` 都紧跟在结算事件之后，两者描述同一次结束。合并后 `agent.completed` 带上结算后的 Agent 状态。Loop 创建失败或启动前被取消的运行没有 Loop 结束迁移，现在也由 `agent.completed` 统一报告。
- **`session.completed` 和 `session.error` 合并为 `agent.completed`。** 一次 Run 的结算是同一个事实，结果和错误列表一起给出。
- **删除 `loop-status`。** 句柄层的 Loop 状态变化与实例层的 `loop.started`、`loop.aborting`、`agent.completed` 重复。生产代码中没有它的订阅者。
- **删除 `session.idle`。** 它固定紧跟在 `session.state_changed(idle)` 之后，没有独立事实。
- **`assistant-message-failed` 改为每次尝试结束都发布。** 一次回复有开始就一定有结束，由载荷里的 `outcome` 区分成功完成、被放弃和失败。
- **工具的最终状态不再通过内容块事件发布。** 它与新增的 `tool_call_completed` 是同一个事实，由 `tool_call_completed` 承载结果，映射层据此生成对外事件。

保留的重叠：`loop.stage` 的 `Before` / `After` 与各业务的开始、结束事件在时间上相邻。`loop.stage` 是统一的执行轨迹，和 `TurnStart`、`TurnEnd`、`Finalized` 成组，覆盖包括跳过在内的所有情况；业务事件只在业务调用实际发生时发布，并带业务结果。两者用途不同，都保留。

## 5. 业务载荷（`properties`）

业务载荷放在事件外层的 `properties` 里，与事件类型定义在同一处，只引用领域类型：`AgentIdentity`、`AgentState`、`RunId`、`SessionId`、`TurnId`、`VisibilityStatus`、`LoopOutcome`、`StopReason`、`LoopErrorReason`、`LoopError`、`AgentError`、`ToolResult`。下面是各载荷的字段，类型名在设计期内可调整。

### 5.1 Agent 生命周期

`agent.created`、`agent.started`、`agent.aborting`、`agent.disposing`、`agent.disposed`，以及同属实例状态机的 `loop.started`、`loop.aborting`，共用一个载荷：实例身份、迁移后的完整 Agent 状态，以及这次迁移涉及的 Run。

```rust,ignore
pub struct AgentLifecycle {
    pub identity: AgentIdentity,
    pub agent_state: AgentState,
    pub run_id: Option<RunId>,
}
```

`agent.created` 和 `agent.disposed` 的 `run_id` 为空。

### 5.2 对外状态

```rust,ignore
pub struct AgentStatusChanged {
    pub identity: AgentIdentity,
    pub status: VisibilityStatus,
}
```

`VisibilityStatus` 取值为空闲、忙碌或等待用户操作。它由实例状态机根据 Agent 状态、Loop 状态和是否有活动 Run 计算。

### 5.3 执行结束

```rust,ignore
pub struct AgentCompleted {
    pub identity: AgentIdentity,
    pub run_id: RunId,
    pub outcome: LoopOutcome,
    pub stop_reason: Option<StopReason>,
    pub abort_requested: bool,
    pub errors: Vec<LoopError>,
    pub instance_error: Option<AgentError>,
    pub agent_state: AgentState,
}
```

| 字段               | 说明                                                               |
| ---------------- | ---------------------------------------------------------------- |
| `outcome`        | 完成、主动停止、被中断、失败                                                   |
| `stop_reason`    | 因预算或扩展要求而停止时的原因                                                  |
| `abort_requested` | 这次运行结束前是否收到过中止请求。中止和自然结束同时发生时，对外仍按中止报告    |
| `errors`         | 这次运行中 Loop 记录的错误，按发生顺序排列                                         |
| `instance_error` | 实例级故障，例如 worker 异常退出；映射 `session.error` 时优先取 `errors`，其中没有错误时才取它 |
| `agent_state`    | 结算后的 Agent 状态。队列里还有已受理的输入时，Agent 保持在运行中                          |

### 5.4 上下文组装

```rust,ignore
pub struct ContextAssemblyStarted {
    pub session_id: SessionId,
    pub run_id: RunId,
    pub turn_id: TurnId,
}

pub struct ContextAssemblyCompleted {
    pub session_id: SessionId,
    pub run_id: RunId,
    pub turn_id: TurnId,
    pub outcome: ContextAssemblyOutcome,
}

pub enum ContextAssemblyOutcome {
    Completed { message_count: usize },
    Failed { reason: LoopErrorReason, message: String },
}
```

`message_count` 是组装得到的上下文里的消息条数，不含系统提示。

### 5.5 模型回复

```rust,ignore
pub struct LlmReplyStarted {
    pub session_id: SessionId,
    pub run_id: RunId,
    pub turn_id: TurnId,
    pub message_id: String,
    pub provider_id: String,
    pub model_id: String,
    pub mode: String,
}

pub struct LlmReplyCompleted {
    pub session_id: SessionId,
    pub run_id: RunId,
    pub turn_id: TurnId,
    pub message_id: String,
    pub provider_id: String,
    pub model_id: String,
    pub mode: String,
    pub created_at_ms: u64,
    pub outcome: LlmReplyOutcome,
}

pub enum LlmReplyOutcome {
    Completed,
    Abandoned { reason: String },
    Failed { error: String },
}
```

| 字段                              | 说明                                                     |
| ------------------------------- | ------------------------------------------------------ |
| `message_id`                    | 这条助手消息的标识，由模型调用在响应开始时给出；模型调用没有给出时由运行时分配。同一次回复的所有内容块共用它 |
| `provider_id`、`model_id`、`mode` | 这次运行选定的模型和模式。未指定模型时，`model_id` 取模型服务实际解析到的模型，`provider_id` 和 `mode` 为空 |
| `created_at_ms`                 | 这条回复被认定的时间，Unix 纪元起的毫秒数                                |
| `LlmReplyOutcome::Completed`    | 模型流成功结束                                                |
| `LlmReplyOutcome::Abandoned`    | 这次尝试在成功结束前被放弃，已有内容作废；目前只有一种情况：被自动重试取代                  |
| `LlmReplyOutcome::Failed`       | 模型流出错、运行被中止，或模型流没有给出结果就结束；`error` 是失败原因                |

### 5.6 内容块

```rust,ignore
pub struct LlmBlockReceived {
    pub session_id: SessionId,
    pub run_id: RunId,
    pub turn_id: TurnId,
    pub block: LlmBlock,
}

pub struct LlmBlock {
    pub message_id: String,
    pub part_id: String,
    pub started_at_ms: u64,
    pub ended_at_ms: Option<u64>,
    pub content: LlmBlockContent,
}

pub enum LlmBlockContent {
    Text { text: String },
    Reasoning { text: String, signature: Option<String> },
    Tool { call_id: String, tool: String, input: Value },
}

pub struct LlmChunkReceived {
    pub session_id: SessionId,
    pub run_id: RunId,
    pub turn_id: TurnId,
    pub message_id: String,
    pub part_id: String,
    pub field: LlmChunkField,
    pub chunk: String,
}

pub enum LlmChunkField {
    Text,
    Thinking,
    ToolInput,
}
```

| 字段                         | 说明                                       |
| -------------------------- | ---------------------------------------- |
| `part_id`                  | 内容块在消息内的标识，形如 `prt_<块索引>`                |
| `started_at_ms`            | 这个内容块的第一个分片到达的时间，Unix 纪元起的毫秒数            |
| `ended_at_ms`              | 内容块完成的时间；只开始未完成时为空                       |
| `LlmBlockContent::Tool`    | 模型输出完一次工具调用时的内容块，`call_id` 与工具调用事件里的标识相同 |
| `LlmChunkField::ToolInput` | 工具入参的增量，内容是部分 JSON 文本                    |

载荷只包含运行时实际产生的信息。wire 结构里运行时从不填写的字段，例如 `synthetic`、`ignored`、`title`，不出现在载荷里；需要时由映射层补默认值。

### 5.7 工具调用

```rust,ignore
pub struct ToolCallStarted {
    pub session_id: SessionId,
    pub run_id: RunId,
    pub turn_id: TurnId,
    pub call_id: String,
    pub tool: String,
    pub input: Value,
    pub block: BlockLocation,
}

pub struct ToolCallCompleted {
    pub session_id: SessionId,
    pub run_id: RunId,
    pub turn_id: TurnId,
    pub call_id: String,
    pub tool: String,
    pub input: Value,
    pub block: BlockLocation,
    pub result: ToolResult,
    pub ended_at_ms: u64,
}

/// 工具调用对应的模型回复内容块的位置。
pub struct BlockLocation {
    pub message_id: String,
    pub part_id: String,
    pub started_at_ms: u64,
}
```

| 字段             | 说明                                |
| -------------- | --------------------------------- |
| `call_id`      | 模型给出的工具调用标识；同一次回复里的每个调用各不相同       |
| `tool`、`input` | 被调用的工具名和模型给出的入参；工具运行时报告了 hook 改写后的有效入参时，`input` 取改写后的值 |
| `block`        | 这次调用在模型回复里对应的内容块，映射层用它定位对外事件里的内容块 |
| `result`       | 工具结果：完成并带输出、失败、被拒绝、被取消、被跳过、结果未知   |
| `ended_at_ms`  | 这次调用结束的时间，Unix 纪元起的毫秒数            |

`ToolResult` 沿用现有领域类型，不另建一套。

### 5.8 Loop 阶段与 waterfall

`loop.stage` 的载荷 `LoopStageNotification` 和三个 waterfall 的入参如下：会话标识、Run 标识、轮次标识，以及阶段或钩子数据。

### 5.9 排队区

事件名称保留，类型在 `session-state-contracts`，发布与公开映射均由 Session State 负责。内部通知不出现在两种事件中。命令的 consumed 表示可调用 summarize，并非已经压缩；断线后通过 V2 queue 查询 readyCommand。空闲且没有阻挡时立即启动的 Prompt 不占排位，不发布快照或消费事件。已排队的 Prompt 在确认接管后发布 consumed。详见[会话排队与互斥](../session-state.md)。

```rust,ignore
pub struct QueuedInput {
    pub submission_id: String,
    pub text: String,
    pub queued_at_ms: u64,
}

pub struct QueueSnapshot {
    pub session_id: String,
    pub queue: Vec<QueuedInput>,
}

pub struct QueueConsumed {
    pub session_id: String,
    pub items: Vec<QueuedInput>,
}
```

| 字段              | 说明                              |
| --------------- | ------------------------------- |
| `submission_id` | 提交标识；与受理回执里的 `commandUuid` 相同   |
| `queued_at_ms`  | State 受理时刻的 Unix 毫秒；领取与原位退回不改变时间   |

### 5.10 Loop 开始

```rust,ignore
pub struct AgentLoopStart {
    pub session_id: SessionId,
    pub submission_id: SubmissionId,
    pub agent_context: AgentContext,
}
```

`agent-runtime/agent.loop_start` 的载荷是这次 Run 的实例上下文，与 `LoopInput.agent_context` 是同一份快照：

- `session_id` 和 `submission_id` 用来把事件归因到具体的提交；外层同样填了 `session_id`。
- `agent_context.presenter` 是受理时冻结的配置快照：工具策略与模型参与运行期决策（模型选择、工具可达性），其余字段与 `agent.md` 的 frontmatter 同名（`mcpServers`、`skills`、`hooks`、`effort`、`memory`、`permissionMode`、`maxTurns`、`initialPrompt`）只用于展示；每个字段都可选，`None` 表示定义或请求没有声明，订阅方不得自行补全。
- `agent_context` 里的身份、模型和工具策略与运行期使用的一致；订阅方不需要再查询运行时。

业务订阅方注册 `AgentLoopStartEvent` 的监听器读取自己关心的字段；发布方以 parallel 分发并等待监听器完成，监听器返回的值被忽略，也不参与调度决策。

## 6. 发布约定

### 6.1 规则

1. **锁外发布。** 状态机迁移在状态锁内完成并暂存结果，释放锁之后按固定顺序发布。监听器不会在持有实例状态锁时执行。
2. **发布时包装。** 每次发布都生成一个新的外层：`uuid`、`timestamp` 取发布时刻，`source` 填 `agent-runtime`，`version` 填 `v1`；同一个业务载荷不重复使用同一个外层。
3. **顺序固定。** 同一场景下的事件顺序见 6.3 和 6.4。一次 Run 内的事件按发生顺序发布。
4. **通知失败不影响运行。** 发布通知失败只记一条 debug 日志，不改变执行结果。
5. **拦截失败计入运行。** waterfall 返回错误时，运行时把它记为这次运行的错误。
6. **没有宿主上下文时不发布。** Loop 引擎或句柄在没有 Cordis 宿主上下文的情况下单独装配时（多见于测试），不产生任何事件，也不调用 waterfall。
7. **有开始就有结束。** 业务调用开始前发布开始事件，返回后发布结束事件；阶段被跳过时两者都不发布。

### 6.2 阶段顺序

`loop.stage` 在每次 Run 中按下面的顺序发布。`turn_id` 只在轮次内的阶段上有值。

```text
LoopStart
  每一轮：TurnStart
          Before / After（上下文组装）
          Before / After（模型请求）
          Before / After（工具执行）
          TurnEnd
          Finalized
LoopEnd
```

- `Before` 在扩展的前置钩子和前置 waterfall 之后、业务调用之前发布。
- 阶段因停止或出错而跳过时，只发布 `After`，其结果为未执行，并带跳过原因。
- 模型没有返回工具调用时，工具执行阶段同样只发布一条未执行的 `After`。
- 各阶段的业务事件在 `Before` 和 `After` 之间发布，见 6.4。

### 6.3 场景与顺序

| 场景          | 事件顺序                                                                                             |
| ----------- | ------------------------------------------------------------------------------------------------ |
| 创建实例        | `agent.created`                                                                                  |
| 受理输入，对外状态变化 | `agent.status_changed`                                                                           |
| 启动 Run      | `agent.started` → `loop.started` → `agent.status_changed`（状态有变化时）→ `agent-runtime/agent.loop_start` → `loop.stage`（从 `LoopStart` 起） |
| 中止 Run      | `agent.aborting` → `loop.aborting` → `agent.status_changed`（状态有变化时）                              |
| Run 结算      | `agent.completed` → `agent.status_changed`（状态有变化时）                                               |
| Run 未能启动 | `agent.completed`。Loop 创建失败或启动前被取消时，没有任何 Loop 事件 |
| 关闭实例        | `agent.disposing` → `loop.aborting`（立即关闭且 Loop 正在运行时）→ Run 结算 → `agent.disposed`                 |

括号里说明的事件只在条件满足时出现。例如 Agent 已经处于运行中时，启动下一个 Run 不会再发 `agent.started`。

### 6.4 一轮内的业务事件

```text
上下文组装：context_assembly_started → context_assembly_completed
模型回复：  llm_reply_started
              llm_block_received（内容块开始）
              llm_chunk_received …（若干小块）
              llm_block_received（内容块完成）
            llm_reply_completed
工具调用：  tool_call_started → tool_call_completed（每个调用一组）
```

上下文组装：

- 业务调用开始时发布 `context_assembly_started`，成功或失败返回时发布 `context_assembly_completed`。
- 运行被取消时，组装以失败结束，`outcome` 为失败，原因是对应的错误类别。

模型回复：

- 模型流只在响应开始时给出一个开始标记，没有逐块的开始标记。正文块和推理块的第一个小块到达时，先发布这个内容块的完整状态（文字为空），再发布这个小块。
- 每个小块各发布一条 `llm_chunk_received`。订阅方按 `part_id` 和 `field` 把小块按顺序拼接，就得到这个内容块的完整内容。
- 内容块完成时发布一条 `llm_block_received`，内容是完整状态。
- 工具入参的小块不发布内容块的开始状态；这个内容块的第一条完整状态在模型输出完这次调用时发布。
- 每次尝试都发布 `llm_reply_started` 和 `llm_reply_completed`。自动重试会产生多个尝试，每个尝试有自己的消息标识，被取代的尝试以被放弃结束。
- 结束事件在发布器释放时也会补发，所以模型流出错、运行被中止和提前返回都不会漏掉。

工具调用：

- `tool_call_started` 只在运行时真正把调用交给工具运行时之前发布。
- 每个调用一定有一条 `tool_call_completed`。没有开始执行就结束的调用，例如运行已被取消、工具运行时不可用，只有结束事件。
- 同时执行的一批调用互不等待：每个调用在开始执行时发布开始事件，在自己的结果返回时立即发布结束事件，不等同批的其他调用。订阅方用 `call_id` 区分是哪一个调用。
- 写入会话的工具结果仍按模型给出调用的顺序排列，与结束事件的先后无关。

## 7. SSE 映射

SSE 事件的名称和载荷保持现状。转换全部放在组合根的映射层：agent-runtime 只发布 4.1 中的领域事件，映射层把领域载荷转换成 wire 结构。

| 内部事件                                     | SSE 事件                  | 转换要点                                         |
| ---------------------------------------- | ----------------------- | -------------------------------------------- |
| `agent-runtime/agent.status_changed`     | `session.state_changed` | 对外状态“忙碌”对应 wire 里的 `running`                 |
| `agent-runtime/agent.status_changed`     | `session.idle`          | 仅当新状态为空闲时发布                                  |
| `agent-runtime/agent.completed`          | `session.completed`     | `outcome` 转换为原因：完成、失败、中止                     |
| `agent-runtime/agent.completed`          | `session.error`         | 显式中止或有错误信息时发布                             |
| `agent-runtime/loop.llm_reply_started`   | `message.created`       | 助手消息头，正文为空                                   |
| `agent-runtime/loop.llm_reply_completed` | `message.updated`       | 仅当 `outcome` 是被放弃或失败时发布，`finish` 为失败并带原因；`reply_aborted` 标签映射为 `MessageAbortedError_001` |
| `agent-runtime/loop.llm_block_received`  | `message.part.updated`  | `LlmBlock` 转换为 wire 的内容块结构                   |
| `agent-runtime/loop.llm_chunk_received`  | `message.part.delta`    | `LlmChunkField` 转换为 wire 的字段名                |
| `agent-runtime/loop.tool_call_completed` | `message.part.updated`  | 结果为完成、失败、被拒绝或被取消时，把工具内容块更新为对应状态；被跳过和结果未知时不发布 |
| `agent-runtime/queue.snapshot`            | `session.queued_command_snapshot` | 提交标识映射为 `commandUuid`，`inputType` 固定 `prompt`，`queuedAt` 取受理毫秒 |
| `agent-runtime/queue.consumed`            | `session.queued_command_consumed` | `commandUuids`、`texts`、`queuedAts` 三个数组按同一次出队的受理顺序对齐 |

实现要点：

- **一个内部事件对应多条 SSE 事件时，注册多条映射。** `agent.status_changed` 和 `agent.completed` 各注册两条，每条映射只产生一种 SSE 事件。
- **节流设置不变。** `session.state_changed` 保留现有的最小发射间隔；`session.idle` 和 `session.error` 不节流。
- **显式中止由 `abort_requested` 标识。** `session.error` 的 `result` 为 `aborted`，`error.name` 为 `MessageAbortedError`，`error.error_code` 为 `MessageAbortedError_001`，`error.data.message` 为 `Request was aborted.`。
- **回复中止通过信封标签区分。** 运行中止时 `loop.llm_reply_completed` 的信封 `meta.tags.reply_aborted` 为 `"true"`；映射为 `message.updated` 时 `info.error` 使用 `{ "message": "Request was aborted.", "code": "MessageAbortedError_001" }`，不把内部取消文案暴露给客户端。
- **运行错误取最后一条 Loop 错误。** 错误列表为空时取实例级故障，`session.error` 的 `result` 为 `error`，`final` 为 `true`。
- **工具内容块的状态来自工具调用事件。** 模型输出完一次工具调用时，`llm_block_received` 把这个内容块发布为运行中；调用结束后，映射层按 `tool_call_completed` 里的 `block` 定位同一个内容块，用 `result` 生成完成或出错状态。
- **转换逻辑是纯函数。** 领域载荷到 wire 结构的转换写成不依赖总线状态的函数，放在独立模块里；`startup.rs` 只负责注册映射。
- **只读取外层的业务载荷。** 内部事件带有统一的外层（见 3.1），映射层从 `properties` 取业务数据；外层的 `uuid` 不对外使用，对外事件的标识仍由总线分配。

显式中止或带错误信息的运行中，SSE 上的顺序是 `session.completed` → `session.error` → `session.state_changed` → `session.idle`。一次运行的终态由 `session.completed` 的 `reason` 给出，`session.error` 提供中止或故障的详情。

`session.status` 不在映射表中。它由 session-controller 监听 `agent.created` 和 `agent.status_changed` 后发布，是 session-controller 的事件。改造后它读取领域载荷，对外输出不变。

其余内部事件不映射到 SSE：

- `agent.created`、`agent.started`、`agent.aborting`、`agent.disposing`、`agent.disposed`、`loop.started`、`loop.aborting`、`loop.stage` 和三个 waterfall。其中 `agent.created` 只被 session-controller 用来补发首次运行时的 `session.status`。
- `agent.asked`、`agent.replied`、`loop.context_assembly_started`、`loop.context_assembly_completed`、`loop.tool_call_started`。它们目前没有对应的 SSE 事件，其中 `agent.asked` 和 `agent.replied` 也暂无仓内消费方。

## 8. 依赖方向

```text
agent-runtime ──> 事件类型与领域类型（契约层）
bootstrap      ──> 事件类型与领域类型（契约层） + core-wire
session-controller ──> 事件类型与领域类型（契约层） + core-wire
```

- agent-runtime 不再依赖 `core-wire`，事件载荷里不出现 wire 类型。
- wire 结构只出现在组合根的映射层和需要对外发布 wire 事件的插件里。
- 事件类型所在的 crate 见 11.1。

## 9. 影响范围

| 位置                                                                                                   | 改动                                                                                                           |
| ---------------------------------------------------------------------------------------------------- | ------------------------------------------------------------------------------------------------------------ |
| 事件类型定义                                                                                               | 按 4.1、4.2 重新定义事件名和载荷                                                                                         |
| `agent-runtime/src/v2/runtime/events.rs`                                                             | 事件投影改为产出 4.1 中的事件；删除 `session.idle`、`session.completed`、`session.error` 和 Loop 结束事件的投影，合并到 `agent.completed` |
| `agent-runtime/src/v2/runtime/state.rs`                                                              | `AgentEvent::LoopFinished` 不再对应独立事件                                                                          |
| `agent-runtime/src/v2/runtime/instance.rs`、`worker.rs`                                               | 按 6.3 的顺序发布                                                                                                  |
| `agent-runtime/src/v2/loop_runtime/handle.rs`                                                        | 删除 Loop 状态通知，句柄不再发事件                                                                                         |
| `agent-runtime/src/v2/loop_runtime/engine.rs`、`phases/mod.rs`                                       | 阶段事件改名；waterfall 改名                                                                                          |
| `agent-runtime/src/v2/loop_runtime/phases/context_assembly.rs`                                       | 发布上下文组装的开始和结束事件                                                                                              |
| `agent-runtime/src/v2/loop_runtime/phases/model_request.rs`、`reply_events_invoke.rs` | 事件改名，载荷改为 5.5、5.6 的领域类型，补上 `run_id` 和 `turn_id`；成功结束时也发布回复结束事件                                               |
| `agent-runtime/src/v2/loop_runtime/phases/tool_execution.rs`                                         | 发布工具调用的开始和结束事件，同时执行的调用在各自返回时发布结束事件，不等整批返回 |
| `agent-runtime/Cargo.toml`                                                                           | 去掉对 `core-wire` 的依赖                                                                                          |
| `bootstrap/src/service/startup.rs`                                                                   | 按 7 重新注册映射，转换逻辑抽到独立模块                                                                                        |
| `session-controller/src/event.rs`                                                                    | 改为读取 `AgentLifecycle`、`AgentStatusChanged` 的领域载荷                                                               |
| `session-management` 的 compact-auto                                                                  | 改为订阅 `LoopStageEvent`，业务载荷在外层的 `properties` 里；事件名变化不需要改代码                                                             |
| `session-management` 的 context、context-prompt、context-attachments、session-meta-title | 改为订阅 `loop.stage` 和 `loop.lifecycle`：阶段事件从外层的 `properties` 里取业务载荷，生命周期拦截只换事件类型，载荷不变 |
| `docs/execution-and-scheduling/agent-loop/03-turn-and-phases.md`                                     | 6.3.1 的事件表改为指向本文                                                                                             |
| 测试                                                                                                   | agent-runtime 的事件与顺序测试、bootstrap 的映射测试按新事件更新                                                                 |

内部事件没有对外兼容要求。新旧事件并行发布的过渡期已经结束：旧事件、它们的发布代码和本仓原来的 `agent-runtime-events` crate 均已删除，订阅方全部改用新事件。

## 10. 验证

1. **事件顺序。** agent-runtime 的集成测试按 6.3 和 6.4 断言每个场景下的事件名和顺序，覆盖创建、启动、中止、结算、关闭，以及上下文组装、模型回复和工具调用的开始与结束。
2. **载荷。** 单元测试断言载荷字段：`agent.completed` 的四种结果和停止原因，模型回复结束的三种结果，上下文组装的成功和失败两种结果，内容块的三种内容类型，工具调用的六种结果。
3. **工具调用的开始与结束配对。** 测试断言正常执行的调用先有开始事件再有结束事件，没有开始执行就结束的调用只有结束事件，两者的 `call_id` 与模型给出的一致。
4. **SSE 输出不变。** 映射层的单元测试对每个内部事件断言转换出的 SSE 事件名和载荷，与改造前的输出逐字段一致。
5. **依赖边界。** `python -B scripts/check_plugin_boundaries.py` 通过，并确认 agent-runtime 的依赖里没有 `core-wire`。
6. **整体编译。** `cargo check --workspace --all-targets --locked` 通过。
7. **端到端。** `apps/server` 的流式信号集成测试通过，确认 SSE 流上的事件名、载荷和各场景的事件集合不变；事件顺序以第 7 节为准。

## 11. 待定项与已知的不统一

### 11.1 事件类型所在的 crate

事件类型和载荷定义在契约仓 CodeAgentContracts 的 `agent-runtime-contracts` crate，模块路径是 `services::execution_and_scheduling::events`。`loop_events` 里的旧事件类型保留并标记为 deprecated；本仓原来的 `agent-runtime-events` crate 已删除。

排队区事件（`agent-runtime/queue.snapshot` 与 `agent-runtime/queue.consumed`）是例外：类型定义在本仓的 `session-state-contracts`，由 Session State 发布后映射为 SSE 通知。它和 session-controller 自有的 `session.status` 同类：事件生产者与唯一消费方都在本仓，没有跨仓契约面。

### 11.2 标识字段的形式

`agent.*` 的载荷用 `identity` 结构体，`loop.*` 的载荷用平铺的 `session_id`、`run_id`、`turn_id`。这是现有契约的差别，本次不统一：waterfall 的入参已经在契约仓里被多方使用，改动它的收益小于成本。

### 11.3 模型请求的叫法

阶段枚举和文档把这个阶段叫“模型请求”（`Phase::ModelRequest`），模型回复的事件名按约定使用 `llm`。两者指同一个阶段。
