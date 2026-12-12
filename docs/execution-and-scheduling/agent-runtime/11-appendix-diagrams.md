# AgentRuntime 设计附录：阶段编号与类图

> 本文是 [AgentRuntime 详细设计 V1.3](../agent-runtime-design.md) 的一部分，包含原设计文档的 15.1、15.2 节。各章内容原样保留，章节编号沿用拆分前的设计文档。

## 15. 附录：数据结构、类图与阶段映射

本章把散落在各节的数据结构集中展示：先给阶段编号，再给三张类图，再逐类说明字段，最后给出“阶段标注的总体时序图”和阶段—类型矩阵。**本章不引入新设计**，只做汇总与索引；与正文冲突时以正文为准。

### 15.1 阶段编号

| 编号 | 阶段 | 触发点 | 一句话 |
|---|---|---|---|
| S0 | 启动与配置 | 插件激活 | 解析 `RuntimeConfig`，装配注册表、会话端口与 Runtime 服务 |
| ① | 实例构建/复用 | `runAgent` 第一步 `acquire_instance` | 抢占位、构造或复用 `AgentInstance` 与 `AgentContext` |
| ② | 会话准备 | 第二步 | `querySession` → `resumeSession` / `createSession` |
| ③ | 映射发布 | 第三步（V2 在创建 future 正文内完成） | `creating` 项移除、`entries` 插入，实例对外可见 |
| ④ | 输入接纳 | 第四步 `accept_input`（V1.3 名 `followup`） | 分配 `SubmissionId`，入排队队列，必要时预建 `ActiveRun(Pending)` |
| ⑤ | Run 执行 | worker 取队首后 | `ActiveRun(Pending → Running)`，`create` → `run()` → 折算 |
| ⑥ | Run 结算 | `RunReport` 返回后 | 写 `settled_reports`、生成 `SubmissionReport`、回收 `ActiveRun` |
| ⑦ | 控制与观测 | `abort` / `dispose` / `status` / `wait`，贯穿 | `AbortReceipt`、`AgentSnapshot`、`AgentError` |

### 15.2 类图

#### 15.2.1 图 A · 入口、配置、实例与会话端口（S0 / ① / ② / ④）

```mermaid
classDiagram
    class RunAgentRequest {
      +SessionId session_id
      +Prompt prompt
      +AgentOptions agent_options
    }
    class Prompt {
      +String text
      +Vec~PromptPart~ parts
    }
    class AgentOptions {
      +AgentId agent_id
      +Option~AgentId~ parent_agent_id
      +String agent_name
      +String agent_type
      +String system_prompt
      +AgentExtras extras
      +Option~ToolPolicy~ tool_policy
      +Option~ModelRef~ model
    }
    class ToolPolicy {
      +Option~Vec~String~~ allow
      +Vec~String~ deny
    }
    class RuntimeConfig {
      +usize max_instances
      +usize max_pending_inputs
      +Duration creation_timeout
      +Duration drain_timeout
      +Duration outcome_retention
      +usize outcome_capacity
      +ModelRef default_model
      +ToolPolicy default_tool_policy
    }
    class AgentContext {
      +AgentIdentity identity
      +u64 generation
      +AgentId agent_id
      +Option~AgentId~ parent_agent_id
      +String agent_name
      +String agent_type
      +String system_prompt
      +Option~AgentExtras~ extras
      +Option~ToolPolicy~ tool_policy
      +Option~ModelRef~ model
    }
    class AgentIdentity {
      +RuntimeId runtime_id
      +SessionId session_id
      +AgentInstanceId agent_instance_id
    }
    class CreationTokens {
      +u64 generation
      +CancellationToken aborted
      +CancellationToken closed
      +CancellationToken shutdown
    }
    class CreationSlot {
      +AgentOptions agent_options
      +CreationTokens tokens
      +CreationFuture result
      +Mutex task
    }
    class AgentRegistry {
      +RuntimeLifecycle lifecycle
      +Map entries
      +Map creating
      +u64 next_generation
    }
    class InstanceAcquisition {
      <<enumeration>>
      Live
      Join
      Create
    }
    class AgentInstance {
      +AgentCtx agent_context
      +SessionId session_id
      +AgentOptions agent_options
      +Arc~RuntimeConfig~ runtime_config
      +Mutex~InstanceState~ state
      +watch snapshot_updates
      +Notify worker_wakeup
      +JoinHandle worker_task
    }
    class SessionDelegate {
      <<interface>>
      +query_session()
      +resume_session()
      +create_session()
    }
    class SessionData {
      +SessionId session_id
      +bool exists
      +bool in_memory
    }
    class RunAgentReceipt {
      +SubmissionId submission_id
      +AgentInstanceId instance_id
      +RunDisposition disposition
    }
    class RunDisposition {
      <<enumeration>>
      Started
      Queued
    }
    RunAgentRequest --> Prompt
    RunAgentRequest --> AgentOptions
    AgentOptions --> ToolPolicy
    RuntimeConfig --> ToolPolicy : default_tool_policy
    RuntimeConfig --> AgentOptions : 补全缺省
    AgentOptions ..> AgentContext : 规范化 + 补全
    AgentContext --> AgentIdentity : identity()
    CreationSlot --> CreationTokens
    InstanceAcquisition --> CreationSlot : Join / Create
    InstanceAcquisition --> AgentInstance : Live
    AgentRegistry --> AgentInstance : entries
    AgentRegistry --> CreationSlot : creating
    AgentRegistry --> SessionId : 索引键
    AgentInstance --> AgentContext
    AgentInstance --> SessionId
    SessionDelegate --> SessionData
    RunAgentRequest ..> RunAgentReceipt : 受理后返回
    RunAgentReceipt --> RunDisposition
```

读图要点：

- `RunAgentRequest` 是唯一入口载体，`Prompt` 与 `AgentOptions` 是它的两个子结构；`AgentOptions` 之后不再单独出现。
- `RuntimeConfig` 只做两件事：为 `AgentOptions` 补缺省、提供全局容量与超时；它不进入 `AgentContext`。
- `AgentContext` 一旦构造完成即固定（同 `Arc` 跨 Run），字段全部是数据，没有服务端口；实例定位与代次在 `identity` + `generation` 中。
- `SessionId` 是注册表键：同一 `session_id` 至多一个活体实例，实例可跨 Run 复用。
- `CreationSlot` / `InstanceAcquisition` 只存在于创建期间：创建完成后从 `creating` 移除、实例进入 `entries`；等待者共享同一个 future 结果，`InstanceAcquisition` 不再出现。
- `SessionDelegate` 的三个方法通过 `Option<SessionData>`（`exists` / `in_memory`）表达查询与准备结果，不再区分查询结果与就绪状态两个枚举。

#### 15.2.2 图 B · 实例运行时状态（④ / ⑤ / ⑥）

```mermaid
classDiagram
    class AgentInstance {
      +AgentCtx agent_context
      +SessionId session_id
      +AgentOptions agent_options
      +Arc~RuntimeConfig~ runtime_config
      +Mutex~InstanceState~ state
      +watch snapshot_updates
      +Notify worker_wakeup
      +JoinHandle worker_task
    }
    class InstanceState {
      +InstanceLifecycle lifecycle
      +Option~AgentError~ fault
      +VecDeque~AcceptedInput~ followup
      +Option~ActiveRun~ active_run
      +VecDeque settled_reports
      +HashMap report_waiters
      +u64 next_submission_seq
      +u64 next_run_seq
      +u64 snapshot_version
    }
    class InstanceLifecycle {
      <<enumeration>>
      Active
      Closing
      Closed
    }
    class AcceptedInput {
      +SubmissionId submission_id
      +Prompt prompt
    }
    class ActiveRun {
      +RunId run_id
      +SubmissionId submission_id
      +RunStage stage
      +CancellationToken cancellation_token
      +Option~Prompt~ pending_prompt
      +Arc~LoopHandle~ loop_handle
      +bool abort_requested
    }
    class RunStage {
      <<enumeration>>
      Pending
      Running
      Finishing
      Continuing
    }
    class RunInput {
      +RunId run_id
      +SubmissionId submission_id
      +Prompt prompt
      +CancellationToken cancellation
    }
    class RunReport {
      +RunId run_id
      +LoopOutcome outcome
      +Option~String~ reply
      +Option~StopReason~ stop_reason
      +usize turn_count
      +UsageSummary usage
      +bool safe_exit
      +Vec~LoopError~ errors
    }
    class LoopHandle {
      <<external · 见 §7.1>>
    }
    class RunExit {
      <<enumeration>>
      Report
      StartFailed
      Unsafe
    }
    AgentInstance *-- InstanceState
    InstanceState *-- FollowupQueue : followup
    InstanceState *-- SteerQueue : steer
    InstanceState o-- ActiveRun : active_run
    InstanceState --> InstanceLifecycle
    ActiveRun --> RunStage
    ActiveRun --> LoopHandle : loop_handle
    RunInput --> Prompt : 本次输入
    ActiveRun ..> RunInput : 启动时构造
    RunReport ..> ActiveRun : 结算依据
    RunExit --> RunReport : Report 时
```

读图要点：

- `AgentInstance` 只有一个 `InstanceState`；所有调度事实都在后者内部，加锁的对象也是它。
- 排队队列可以有 N 条 `AcceptedInput`；`active_run` 至多 1 条 `ActiveRun`，这是“同一实例最多一个 Run”的结构表达。
- `ActiveRun` 与 `RunReport` 是**同一次 Run 的两端**：前者记录调度事实，后者记录执行结果；两者都按 `RunId` 关联。`loop_handle` 在 `create` 成功后写入，`run()` 返回后随 `ActiveRun` 回收，不跨 Run 复用。
- `RunInput` 不是存储结构，只在 `create` 前组装为 `LoopInput`，包含本次输入与取消令牌。

#### 15.2.3 图 C · 结果、控制与观测（⑥ / ⑦）

```mermaid
classDiagram
    class SubmissionReport {
      +SubmissionId submission_id
      +Option~RunId~ run_id
      +SubmissionOutcome outcome
      +bool abort_requested
      +Vec~AgentError~ errors
    }
    class SubmissionOutcome {
      <<enumeration>>
      Executed
      CancelledBeforeStart
      NotProcessed
    }
    class NotProcessedReason {
      <<enumeration>>
      Failed
      StartFailed
      Faulted
      Closing
    }
    class AgentSnapshot {
      +AgentIdentity identity
      +AgentState agent_state
    }
    class AgentState {
      -VisibilityStatus status
      +LoopStatus loop_status
      +AgentStatus agent_status
    }
    class AgentStatus {
      <<enumeration>>
      Creating
      Running
      Pending
      Aborting
      Idle
      Disposing
      Disposed
    }
    class AbortReceipt {
      +AgentInstanceId instance_id
      +Option~RunId~ run_id
      +AbortDisposition disposition
    }
    class AbortDisposition {
      <<enumeration>>
      Accepted
      AlreadyInterrupting
      NotRunning
      StaleRun
    }
    class AgentError {
      <<enumeration>>
      InvalidInput
      ConfigError
      NotFound
      Closing
      ClosingDuringCreation
      Disposed
      RuntimeClosed
      InstanceLimit
      QueueFull
      CreationTimeout
      CreationInterrupted
      WorkerFaulted
      InstanceFaulted
      LoopCreateFailed
      SessionUnavailable
      SessionLoadFailed
      SessionCreateFailed
      SessionNotFound
      AgentOptionsConflict
      StaleInstance
      StaleReport
      CleanupTimeout
      ReportExpired
      UnknownId
      CancelledBeforeStart
    }
    class RuntimeLifecycle {
      <<enumeration>>
      Open
      Closing
      Closed
    }
    class ShutdownMode {
      <<enumeration>>
      Graceful
      AbortActive
    }
    class RunReport {
      <<external · 见 §7.1>>
    }
    class AgentIdentity {
      <<external · 见 §6.1>>
    }
    SubmissionReport --> SubmissionOutcome
    SubmissionReport --> RunReport : Executed 时
    SubmissionOutcome --> NotProcessedReason
    AgentSnapshot --> AgentState
    AgentSnapshot --> AgentIdentity
    AgentState --> AgentStatus
    AgentState --> LoopStatus
    AbortReceipt --> AbortDisposition
    ShutdownMode ..> RuntimeLifecycle : 关闭迁移
```

读图要点：

- `SubmissionReport` 是**对外可见**的结果载体；`RunReport` 是 Loop 的原始结论，`Executed` 时被包进 `SubmissionReport`。
- `NotProcessedReason::Failed` 携带前一 Run 的 `run_id` 与原始 `LoopError` 列表；其余变体为单元变体。
- `AgentSnapshot` 是只读派生视图，只含 `identity` 与查询时刻的 `AgentState`；`AgentState.status` 由实例事实 + Run/Loop 现算，不是存储的原始值。
- 契约 `AgentSnapshot` 只有 `{ identity, agent_state }`，只在 `snapshot_view()` 查询时组装；`AgentState` 同时承载 `status`（idle/busy/requires_action）、`loop_status` 与 `agent_status`（creating/running/pending/aborting/idle/disposing/disposed）。
- `AgentError` 是唯一的错误枚举，覆盖入口、会话、控制、清理四类失败；不再按模块各搞一套。
- `RuntimeLifecycle` / `ShutdownMode` 只在 Runtime 关闭路径使用。
