# Agent Loop 设计：Loop 的状态和上下文

> 本文是 [Agent Loop 设计](../agent-loop-design.md)的一部分，包含原设计文档的第 4、5 章。各章内容原样保留，章节编号沿用原设计文档。

> **已被取代的规则。** 第 4 章把 `LoopControl` 描述为控制状态和停止原因的唯一权威，第 5 章用 `retryable` 标记表示错误是否允许恢复。这两处已由 [停止逻辑重设计](10-stop-logic-design.md) 取代：停止状态由 `StopState` 保存，是否重试不再看错误的 `retryable` 标记。

## 4. Loop 状态

```mermaid
stateDiagram-v2
    direction LR
    [*] --> Idle
    Idle --> Running: 获得启动许可并开始执行
    Running --> Interrupting: Loop 收到当前 Run 的 Abort
    Running --> Idle: 正常完成、主动停止或失败后完成必要清理
    Interrupting --> Idle: 并行清理已完成且 Loop End 已结束
```

~~~rust
enum LoopStatus {
    Idle,
    Running,
    Interrupting,
}
~~~

```rust
struct LoopControl {
    run_id: RunId,
    status: LoopStatus,
    stop_reason: Option<StopReason>,
    cancel: CancellationToken,
    abort_requested: bool,
}
```

`LoopControl` 是控制状态和停止原因的唯一权威。`abort()` 原子校验 `RunId`，将 `Running` 切换为 `Interrupting`，登记 Abort 原因并触发取消令牌。`should_stop()` 在各停止检查点读取控制状态。Finalize 和 Loop End 读取 `LoopControl` 的停止快照并写入 `TurnReport.stop_reason` 或 `LoopReport.outcome`。

Idle 表示没有活动 Loop，或当前 Loop 已完成必要清理。Running 包含正常执行、等待工具、自然收尾和等待续推决策。Interrupting 表示 Runtime 已受理 Abort，正在取消和收尾。

工具等待用户反馈时，Loop 仍为 Running。RequireAction 是 Runtime 或 ActionProjection 的派生视图，不属于 Loop 状态。

`LoopHandle` 的完整方法声明见第 [14.1](07-runtime-interface.md#141-对外暴露的方法) 节。主动停止由 LoopEngine 内部控制逻辑登记，Runtime 不通过 LoopHandle 直接提交停止原因。

`LoopControl` 是 Loop 内部实现，不属于 Runtime 的调用契约。Runtime 通过 `LoopHandle::abort()` 发送中断请求，通过 `LoopHandle::status()` 读取只读快照。Runtime 不直接读写 `LoopContext`，也不直接操作 `LoopControl`。

## 5. LoopContext

LoopContext 是 Loop 的唯一业务上下文，逻辑上包含 Runtime 传入的 AgentContext、当前 Turn 数据、模型上下文、模型响应和 ToolCall、工具结果、累计 Usage、运行限制、错误事实和续推历史以及扩展数据。

~~~rust
struct LoopContext {
    identity: RunIdentity,
    agent_context: AgentContext,
    current_turn: Option<TurnState>,
    turn_history: Vec<TurnReport>,
    usage: UsageSummary,
    limits: LoopLimits,
    errors: LoopErrorState,
    continuation_history: Vec<ContinuationRecord>,
    payload: LoopPayload,
}
~~~

`LoopContext` 在 `LoopHandle::run()` 内部初始化。`LoopInput.context` 提供 Runtime 传入的 `AgentContext` 快照，Loop 可以保存其共享句柄并在多个 Turn 中读取。一个 Run 只创建一个 `LoopContext`，同一 Run 内的所有 Turn 复用它；下一个 Runtime Run 会通过新的 `LoopInput` 创建新的 `LoopContext`。

### 5.1 LoopContext 字段

| 字段 | 作用 | 生命周期与写入方 |
|---|---|---|
| `identity` | 保存本次运行的 `RuntimeId`、`SessionId`、`AgentInstanceId`、`SubmissionId` 和 `RunId`，用于事件、结果和错误关联。 | Run 级。创建 Loop 时初始化，运行期间只读。 |
| `agent_context` | 保存 Runtime 传入的 AgentContext，提供 Agent 实例级共享数据和服务访问入口。 | 由 Runtime 持有实例级所有权，Loop 只保存并使用引用或共享句柄。 |
| `current_turn` | 保存当前 Turn 的阶段状态和阶段产出，包括 `TurnId`、ModelContext、模型结果、ToolCall、工具结果、请求提交事实和 Turn 级用量。 | Turn 级。Turn Start 创建，Finalize 和 Turn End 完成后移动到 `turn_history`。 |
| `turn_history` | 按 `TurnId` 顺序保存已经完成结算的 TurnReport，供最终 LoopReport 使用。 | Run 级。Turn End 后追加，只读。 |
| `usage` | 汇总本 Run 已知的模型请求次数、输入和输出 Token、工具调用次数及其他计量数据。 | Run 级。各阶段报告事实，Finalize 统一归并。达到限制后由 LoopEngine 登记停止原因。 |
| `limits` | 保存 `max_turns`、`max_tokens`、`max_tool_calls` 和 `max_continuations` 等运行限制。 | Run 级。创建时确定，普通扩展不能降低限制或清除已达到的限制。 |
| `errors` | 保存当前 Turn 及整个 Run 的结构化错误事实，供 Finalize、TurnReport 和 LoopReport 使用。 | 当前 Turn 错误在 Turn Start 前清空，Run 历史只追加。错误写入由 LoopEngine 统一完成。 |
| `continuation_history` | 保存每次询问扩展得到的续推决定、对应的 TurnId 和最终是否开启下一 Turn。本轮没有出错且有工具调用的轮次不询问，没有记录。 | Run 级。Turn End 后追加，只读。 |
| `payload` | 保存扩展模块在运行过程中读写的数据：当前 Turn 的工作数据、跨阶段和跨 Turn 传递的扩展数据，以及本次 Run 的用户输入覆盖。类型 `LoopPayload` 定义在契约层。 | 由扩展通过 Waterfall 直接读写。不得覆盖身份、错误、用量和生命周期事实。 |

`LoopContext` 的字段按所有权分为三类。`identity`、`agent_context` 和 `limits` 在整个 Run 内保持有效。`current_turn` 保存当前 Turn 的临时数据。`turn_history`、`usage`、`errors.history` 和 `continuation_history` 保存需要跨 Turn 延续的事实。实时停止状态由 `LoopControl` 管理，不复制到 `LoopContext`。已结算轮次只保留 TurnReport，不再保留 `LoopTurn` 工作数据。

### 5.2 LoopPayload

`LoopPayload` 定义在 `agent-runtime-contracts`。生命周期与 Phase Waterfall 将它交给监听器，监听器通过返回值回写数据。事件和 Waterfall 类型由 `agent_runtime_contracts::services::execution_and_scheduling` 导出。

~~~rust
struct LoopPayload {
    agent_context: Arc<AgentContext>,
    /// 对本次 Run 用户输入的覆盖；None 表示沿用创建 Loop 时绑定的输入。
    prompt: Option<Prompt>,
    stop_signal: Option<StopSignal>,
    turn: LoopTurn,
    extras: BTreeMap<String, String>,
}

struct LoopTurn {
    messages: Vec<KernelMessage>,
    model_response: String,
    tool_calls: Vec<String>,
    tool_results: Vec<ToolResult>,
}
~~~

| 字段 | 作用 | 生命周期 |
|---|---|---|
| `agent_context` | 与本次 Run 输入共享的 Agent 实例快照。 | Run 级。 |
| `prompt` | 对本次 Run 用户输入的覆盖。`None` 表示不修改。 | Run 级。Waterfall 监听器写入后，Loop 在收到返回的 `LoopPayload` 时立即采纳：之后的会话写入与请求装配使用覆盖值；已经写入会话或已经装配的消息不会被改写。采纳后覆盖被取走，后续 Waterfall 不再看到它。 |
| `stop_signal` | 外部停止请求的契约字段，包含 `StopReason` 和来源。 | Run 级。 |
| `turn` | 当前 Turn 的工作数据，三个普通 Phase 的输入与产出。`messages` 由 Context Assembly 生成，`model_response` 和 `tool_calls` 由 Model Request 生成，`tool_results` 由 Tool Execution 生成。 | Turn 级。Turn Start 时重置，结算后清空。 |
| `extras` | 同一 Run 内供多个扩展共享的键值数据，用于跨阶段、跨 Turn 传递信息。 | Run 级。整个 Run 保留，归档 Turn 时不随之移走。 |

### 5.3 LoopPromptWaterfall

`agent-runtime/loop.prompt` 在用户输入写入会话前发布，监听器返回 `LoopPromptOutput::Continue { prompt }` 以完整替换本次 Run 的用户输入，或返回 `LoopPromptOutput::Abort { reason }` 在输入落库前拒绝本次 Run。事件入参只携带会话、Run、提交标识、输入来源和当前 `Prompt`；运行身份、限额、取消令牌和 AgentContext 不参与改写。执行顺序为：Loop 启动后先派发 Prompt waterfall，再进入 `BeforeLoopStart` 生命周期 waterfall，最后写入用户输入。

`LoopTurn` 只描述当前 Turn 的工作数据，结算后即清空，不按轮次归档。最近一个已结算轮次的助手文字回复单独保留，运行正常结束时作为 `LoopReport.reply`。

`LoopErrorState` 是 Loop 内错误事实的唯一写入入口。阶段或扩展返回错误后，执行器立即将错误类型、错误原因和当前阶段写入 `current_turn`，再把错误返回给上层调度。后续 `Finalize`、Continuation Waterfall 和 `LoopReport` 都读取这份记录，不通过重新解析错误文本判断原因。

~~~rust
struct LoopErrorState {
    current_turn: Vec<LoopError>,
    history: Vec<LoopError>,
}

struct LoopError {
    turn_id: Option<TurnId>,
    phase: ErrorPhase,
    error_type: LoopErrorType,
    reason: LoopErrorReason,
    message: Option<String>,
    retryable: bool,
}

enum ErrorPhase {
    ContextAssembly,
    ModelRequest,
    ToolExecution,
    Finalize,
    Continuation,
    LoopEnd,
}

enum LoopErrorType {
    PhaseFailed,
    Cancelled,
    LimitReached,
    FinalizeIncomplete,
    CleanupFailed,
}

enum LoopErrorReason {
    ContextAssemblyFailed,
    ContextLimitExceeded,
    ModelRequestFailed,
    ToolExecutionFailed,
    ContinuationWaterfallFailed,
    StopRequested,
    AbortRequested,
    FinalizeFailed,
    CleanupListenerFailed,
}
~~~

### 5.3 LoopError 字段

| 字段 | 作用 |
|---|---|
| `turn_id` | 指明错误发生在哪个 Turn。Run 初始化、Loop End 或没有活动 Turn 的错误使用 `None`。 |
| `phase` | 指明错误发生的阶段，便于决定是否需要 Finalize、是否允许续推以及定位日志。 |
| `error_type` | 表示错误的处理类别。`PhaseFailed` 表示阶段业务失败，`Cancelled` 表示协作取消，`LimitReached` 表示运行限制触发，`FinalizeIncomplete` 表示结算未完成，`CleanupFailed` 表示清理监听器失败。 |
| `reason` | 表示更具体的原因，用于策略判断和统计。它与 `error_type` 分开，避免从错误文本推断业务原因。 |
| `message` | 保存面向日志和诊断的补充文本。它不能作为流程分支判断依据。 |
| `retryable` | 表示错误是否允许外部续推模块提出恢复请求。最终能否续推仍由停止状态和运行限制共同决定。 |

`ErrorPhase` 标记错误的发生位置。`ErrorPhase::Continuation` 覆盖 Waterfall 执行错误，`ErrorPhase::LoopEnd` 覆盖运行级收尾错误。`LoopErrorReason` 是稳定的结构化原因枚举，新增原因需要同步更新对应的错误分类和验收场景。

`LoopErrorState` 的两个字段分别承担当前结算和 Run 级审计职责。`current_turn` 只保存正在结算的 Turn 的错误，供 Finalize 生成 `TurnReport`。`history` 保存已经归档的所有错误，供 `LoopReport` 和运行日志使用。Finalize 归档时按错误唯一事实去重，避免同一个阶段错误同时出现在当前列表和历史列表中形成重复统计。

每轮发布 `Turn Start` 前清空 `errors.current_turn`。阶段失败时追加一条 `LoopError`，同一错误只记录一次。`Finalize` 将当前 Turn 的错误事实归档到 `errors.history` 并带入 `TurnReport.errors`。Finalize 自身失败也在本轮报告生成前归档。结算之后发生的续推或清理错误直接追加到 `errors.history`，有对应 Turn 时填写 `turn_id`。Run 结束时，`LoopReport.errors` 从该历史生成。

主 Loop 任务独占 LoopContext。普通 Handler 依次获得可变借用。并发工具使用独立 ToolContext，最后由 Tool Execution Handler 按顺序归并。
