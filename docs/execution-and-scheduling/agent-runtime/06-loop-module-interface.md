# AgentRuntime 设计：Loop 模块接入契约

> 本文是 [AgentRuntime 详细设计 V1.3](../agent-runtime-design.md) 的一部分，包含原设计文档的第 7 章。各章内容原样保留，章节编号沿用拆分前的设计文档。

## 7. Loop 模块接入契约

Runtime 与 Loop 之间只有一组传值（`LoopInput` / `LoopReport`）、一组控制（取消令牌 + `abort()` + `status()`）和一条证明（`run()` 返回且 `safe_exit`）。类型与语义按 Loop V5 的定义，Runtime 侧只加一层折算。

### 7.1 调用与返回：`create` → `run()` → `LoopReport`

```rust
// Loop 侧（core-services）：Runtime 直接依赖这些入口。
trait LoopFactory: Send + Sync {
    type Handle: LoopHandle;
    fn create(&self, input: LoopInput) -> Result<Self::Handle, LoopCreateError>;
}

trait LoopHandle: Send + Sync {
    fn run_id(&self) -> &RunId;
    fn status(&self) -> LoopStatus;                         // 同步只读观测
    fn run(&self) -> impl Future<Output = LoopReport> + Send; // 调用方 await；V2 实现写成 async fn
    fn abort(&self) -> AbortResult;                         // 同步，只确认受理
}

// Runtime 侧：一次 Run 的结算载体，由 LoopReport 折算而来。
pub struct RunReport {
    pub run_id: RunId,
    pub outcome: LoopOutcome,             // 原样透出：Completed / Stopped / Interrupted / Failed
    pub reply: Option<String>,            // LoopReport.reply 直取
    pub stop_reason: Option<StopReason>,  // LoopReport.stop_reason 直取
    pub turn_count: usize,                // turns.len()
    pub usage: UsageSummary,              // LoopReport.usage 直取
    pub safe_exit: bool,                  // 见下
    pub errors: Vec<LoopError>,           // Loop 的结构化错误，原样透出
}

// V1.3 的结算输入枚举。V2 的等价载体是 execute_run 的
// Result<Option<LoopReport>, AgentError>：Ok(None) = 启动前取消，
// Err(LoopCreateFailed) = create 失败，身份不匹配按 AgentError::StaleReport 处理。
pub(crate) enum RunExit {
    Report(RunReport),                 // run() 正常返回并折算成功
    StartFailed(LoopCreateError),      // create 失败，未进入 Loop
    Unsafe(UnsafeExit),                // panic / 身份不匹配，无可用报告
}
```

`LoopFactory` 由 Loop 模块自己实现（V2 在 `v2/loop_runtime/mod.rs` 的 `LoopEngine`，经 crate 根导出为 `DefaultLoopFactory`），Runtime 只持有注入的泛型工厂 `Arc<F>`（`F: LoopFactory`）。它没有 Run 级状态（Run 状态在 `LoopHandle` 与 `LoopContext` 里），所以一个工厂可以被多个实例共享；每调一次 `create` 才产出一个绑定 `RunId` 的句柄。

折算规则：

| `RunReport` 字段 | 来源 | 规则 |
|---|---|---|
| `run_id` | `LoopReport.run_id` | 必须等于 `ActiveRun.run_id`，且 `runtime_id` / `session_id` / `agent_instance_id` / `submission_id` 都与实例一致；否则按 `StaleReport` 置 fault 并丢弃 |
| `outcome` | `LoopReport.outcome` | 原样透出，Runtime 不改写、不重判 |
| `reply` | `LoopReport.reply` | 原样透出；完成时承载最后一轮交付正文 |
| `stop_reason` | `LoopReport.stop_reason` | 原样透出；预算或扩展停止原因不由 Runtime 解释 |
| `turn_count` | `LoopReport.turns.len()` | `usize`；`TurnSummary` 只计数，明细留在 Loop |
| `usage` | `LoopReport.usage` | `UsageSummary` 直接携带 |
| `errors` | `LoopReport.errors` | `LoopError` 原样透出，不解析 `message` |
| `safe_exit` | `run()` 正常返回 且 `cleanup.completed && cleanup.safe_to_release && cleanup.errors` 为空 | 唯一能启动同实例下一 Run 的证明 |

`safe_exit` 是 Runtime 的派生字段，取自 `LoopReport.cleanup`：清理监听器全部返回且无失败才为 `true`（`Loop §13.1` 的 `CleanupReport` 汇总失败事实）。`LoopReport.continuation_history` 与清理明细不折进 `RunReport`——它们是 Loop 的内部审计，Runtime 一旦消费就会长出第二套续推判定。

失败分类只有三类，各自对应明确的终态：

| 失败点 | 终态 | 实例 |
|---|---|---|
| `create` 返回 `Err(LoopCreateError)` | 该输入 `NotProcessed(StartFailed)`，`run_id` 保留 | 保持 `Active`，可继续接输入 |
| `run()` 正常返回但报告身份不匹配 | 该输入 `NotProcessed(Faulted)`，错误为 `StaleReport` | 置 `fault` |
| `run()` panic（`JoinError`） | 该输入 `NotProcessed(Faulted)`，等待者收到 `WorkerFaulted` | 置 `fault` |

Runtime 只在 `run()` 正常返回时产生 `RunReport`，不合成业务结论。`create` 后未 `run()` 就放弃的句柄（例如创建成功后实例立即进入故障或关闭）直接丢弃：`create` 只准备结构，不启动业务。

`UnsafeExit` 是 V1.3 的内部枚举，只有两个变体：`LateResult`（`LoopReport` 身份与当前 Run 不一致）与 `WorkerPanic(JoinError)`（子任务 panic）。V2 用 `AgentError::StaleReport`（任一身份字段不匹配）与 `AgentError::WorkerFaulted`（子任务 panic / join 失败）承载同一分类。两者都表示"这次 Run 没有可用的 `LoopReport`"，统一走实例故障路径。

### 7.2 取消与状态：句柄即边界

V5 把控制挂在句柄上，Runtime 不再需要与 Loop 同形的 `LoopControl` trait。三个动作的用法如下：

| 动作 | Loop 侧签名 | Runtime 用法 |
|---|---|---|
| 观测 | `status() -> LoopStatus`（同步） | 读取快照时只读采样一次，写回状态机里的 `loop_status` 并随本次返回值给出；采样不发布到 `watch`。一种情况下采到的空闲不写回：这次 Run 仍占用活动槽位、尚未进入续推占位（见[状态、配置与错误模型](08-state-config-and-errors.md) 第 9.2 节） |
| 取消（已进 Loop） | `abort() -> AbortResult`（同步） | 锁内登记后锁外调用，只确认受理；实际结束等 `run()` 返回 |
| 取消（未进 Loop） | `LoopInput.cancel` | 触发令牌；worker 在 `create` / `run()` 前检查，按 `CancelledBeforeStart` 结算 |

两条取消路径都要发：令牌覆盖“还没进 Loop”，`abort()` 覆盖“已进 Loop、要按 Loop 的规则收尾”。受理回执与 Loop 的真实结果分开记录，`abort_requested` 不参与 `LoopOutcome` 的判定。

| Runtime 受理时刻 | 发给 Loop 的控制 | 回执 | 该输入终态 |
|---|---|---|---|
| `ActiveRun.stage == Pending` | 只触发令牌，不调 `abort()`；启动前放弃该 Run | `Accepted` | `CancelledBeforeStart` |
| `Running`（`loop_handle` 已写入） | 令牌 + `handle.abort()` | `Accepted` / `AlreadyInterrupting` | 由 `LoopReport` 决定 |
| `Continuing`（已进入续推占位） | 只置 `abort_requested`，只触发令牌，不调 `handle.abort()`，不改写报告、不动队列 | `Accepted`（此前已请求过中止时为 `AlreadyInterrupting`） | 已产生的 `RunReport` |
| `Finishing`（`run()` 已返回） | 只置 `abort_requested`，不改写报告、不动队列 | `Accepted` | 已产生的 `RunReport` |
| 无活动 Run | 不预置任何状态 | `NotRunning` | 不产生输入 |

`StaleRun` 由 Runtime 判定：句柄与 `RunId` 一对一，句柄本身指不错 Run；Runtime 只要在转发前比对“调用方指定 `RunId` 与 `active_run.run_id`”，就能给出确定答案，绝不把旧目标重定向到当前 Run（`AgentHandle::abort_run` 走这条路径）。`LoopStatus::Idle` 不能作为“可以启动下一 Run”的依据：Loop 在 `Loop End` 并完成清理后才发布 `Idle`，但 Runtime 只认 `run()` 返回且 `safe_exit == true`。

停止请求不经过 Runtime：`StopReason` 由 Loop 内部登记（限制、主动停止、续推策略），Runtime 不提供 `request_stop` 式入口，也不解释预算。

### 7.3 运行预算的归属

运行预算（轮次 / Token / 时长 / 工具调用上限）由 Loop 模块自身的配置与策略决定：`LoopContext.limits` 在 `create` 时由 Loop 侧固化，Loop 在 Finalize 与硬门禁里判断是否耗尽。Runtime 不注入预算、不解释预算，也不提供第二套“运行截止时间”参数。

需要提前结束一次运行，调用方用 `abort(sessionId)`（只知会话时）或 `AgentHandle::abort_run(runId)`（持有句柄、要精确停某次 Run 时），取消后用 `wait` 取终态。这条路径不会伪造 Loop 的结果：`RunReport.outcome` 始终来自 Loop，Runtime 只在 `SubmissionReport` 里记录自己的调度事实（例如 `CancelledBeforeStart`、`NotProcessed(StartFailed)`）。

### 7.4 安全退出、panic 与超时

- **唯一的安全退出证明**：`run()` 正常返回、`LoopReport` 的 `runtime_id` / `session_id` / `agent_instance_id` / `submission_id` / `run_id` 全部与当前 Run 和实例一致、`cleanup` 无失败。`LoopStatus::Idle`、事件送达、调用方断开、超时都不算。
- **panic 隔离**：`run()` 在每 Run 的独立子任务里执行，worker 通过 `JoinHandle` 观测；panic 变成 `JoinError`，worker 存活并继续结算——当前输入 `NotProcessed(Faulted)`，实例置 `fault`。若直接在 worker 内 `await run()`，一次 panic 会让 worker 一起退出，这条输入就没有终态。
- **超时**：Loop 侧的清理没有超时参数，Runtime 用自己的 `drain_timeout` 兜底 `dispose` / `shutdown` 的等待。超时后保持 `Closing`（或 `Finishing`）并返回 `CleanupTimeout`，不发布虚假的 `Closed`。
