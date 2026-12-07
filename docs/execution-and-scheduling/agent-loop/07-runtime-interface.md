# Agent Loop 设计：Loop 与 Runtime 之间的接口

> 本文是 [Agent Loop 设计](../agent-loop-design.md)的一部分，包含原设计文档的第 14 章。各章内容原样保留，章节编号沿用原设计文档。

## 14. Loop 与 Runtime 接口契约

### 14.1 对外暴露的方法

`LoopFactory` 负责创建 Loop，`LoopHandle` 负责启动、观察和控制当前 `RunId` 对应的 Loop。

~~~rust
trait LoopFactory: Send + Sync {
    async fn create(
        &self,
        input: LoopInput,
    ) -> Result<LoopHandle, LoopCreateError>;
}

trait LoopHandle: Send + Sync {
    fn run_id(&self) -> RunId;
    fn status(&self) -> LoopSnapshot;
    async fn run(&self) -> LoopReport;
    async fn abort(&self) -> AbortResult;
}

struct LoopSnapshot {
    status: LoopStatus,
}

enum AbortResult {
    Accepted,
    AlreadyInterrupting,
    NotRunning,
}
~~~

| 方法 | 调用语义 |
|---|---|
| `LoopFactory::create(input)` | 根据 `LoopInput` 创建绑定到指定 `RunId` 的 LoopHandle。该调用只准备本次 Run，不初始化运行中的 `LoopContext`，也不启动业务执行。 |
| `LoopHandle::run_id()` | 返回该句柄绑定的 `RunId`。 |
| `LoopHandle::status()` | 读取当前 Loop 状态快照。该快照只用于 Runtime 观测和派生 `AgentStatus`，不能作为 Run 已安全退出的证明。 |
| `LoopHandle::run()` | 执行本次 Run，完成 `Loop End` 后返回 `LoopReport`。 |
| `LoopHandle::abort()` | 对该句柄绑定且已进入执行的 Run 请求中断，返回受理结果。Loop 在 `Interrupting` 中等待并行清理，再执行 `Loop End`。调用方通过 `run()` 的完成结果等待退出。 |

LoopEngine 内部根据运行限制、续推判定、阶段错误和控制检查登记停止原因。登记后的停止状态由后续停止检查点读取，决定是否开启下一 Turn，并进入收尾。

每个 `LoopHandle` 只允许成功调用一次 `run()`。重复调用属于句柄使用错误。Runtime 对尚未进入 Loop 的 Pending Run 只触发 `LoopInput.cancel`，不调用 `abort()`；Loop 在 `run()` 启动前检查令牌并直接结束启动流程。进入执行后，Runtime 同时触发取消令牌并调用 `abort()`。`abort()` 只确认请求是否受理，不能替代 `run()` 返回的 `LoopReport`。

#### 14.1.1 Loop 句柄携带宿主上下文

默认实现 `LoopEngine` 可以通过 `with_plugin_ctx(PluginRunContext)` 携带 Loop 所处 Cordis 宿主的运行上下文。`create` 创建 `DefaultLoopHandle` 时把该上下文按值复制到句柄，句柄通过 `plugin_ctx()` 读取；未经装配时 `plugin_ctx()` 返回 `None`，其余行为不变。

生产装配中，上下文由 `plugin.rs` 的 `apply` 入参沿 `AgentRuntime::with_model → LoopEngine` 传递。宿主未提供模型时 `apply` 使用 `AgentRuntime::default()`，这条路径没有宿主上下文，句柄的 `plugin_ctx()` 为 `None`。上下文只随句柄创建绑定，`run()` 不读取它；Loop 内消费该上下文（登记托管任务、查询服务、发布事件）由后续变更定义，不在本节范围内。

### 14.2 Runtime 调用边界

Runtime Supervisor 负责创建 Loop、绑定 SessionId/AgentInstanceId/SubmissionId/RunId、传入同一个 AgentContext 和取消令牌、等待 LoopReport，并根据安全退出结果决定是否允许 AgentInstance 继续调度 Follow-up。Runtime 只消费 `LoopReport`，不构造、不读取 `LoopContext`，不重新判断 `LoopOutcome`。

Loop 不知道 Runtime 的 Follow-up FIFO，也不直接启动下一个 Loop。

#### 14.2.1 Runtime 启动 Loop

```mermaid
sequenceDiagram
    participant R as Runtime Supervisor
    participant F as LoopFactory
    participant L as LoopHandle
    participant E as LoopEngine
    participant S as Runtime 状态协调器

    R->>S: 预留 RunSlot，创建 RunId 和取消令牌
    R->>F: create(LoopInput)
    F-->>R: LoopHandle
    R->>L: run()
    L->>E: 初始化 LoopContext
    E->>E: Loop Start，进入 Running
    E->>E: 执行多个 Turn
    E->>E: Loop End，生成 LoopReport
    E-->>L: 返回 LoopReport
    L-->>R: 完成结果
    R->>S: 校验 run_id，折算 RunReport，依据 safe_exit 决定 Follow-up
```

Runtime 在 `create` 前完成 `RunId`、`SubmissionId`、`AgentContext` 和取消令牌的绑定。`create` 只准备 Loop，不启动业务执行。`run()` 是唯一的执行入口。Runtime 通过 `run()` 返回的 `LoopReport` 完成 Run 结算，并依据 `run_id`、`cleanup` 和报告完整性确认安全退出。

#### 14.2.2 Runtime 中断 Loop

```mermaid
sequenceDiagram
    participant H as Host
    participant R as Runtime Supervisor
    participant L as LoopHandle
    participant C as LoopControl
    participant E as LoopEngine
    participant P as 清理监听器
    participant S as Runtime 状态协调器

    H->>R: abort(session_id / run_id)
    R->>S: 校验目标 Run，登记 Abort 意图
    R->>L: 触发 LoopInput.cancel
    R->>L: abort()
    L->>C: 原子切换 Running → Interrupting
    C->>C: 触发当前 Run 的取消令牌
    C-->>R: AbortResult::Accepted
    E->>E: 当前操作协作取消，完成 Finalize 和 Turn End
    E->>P: ctx.parallel(cleanup)
    P-->>E: 所有清理监听器返回
    E->>E: 汇总 CleanupReport，执行 Loop End
    E-->>L: 返回 Interrupted LoopReport
    L-->>R: 完成结果
    R->>S: 确认安全退出，回收 RunSlot
```

`abort()` 的返回只确认中断请求已受理。Runtime 继续等待同一个 `run()` 任务结束。Loop 在 `Interrupting` 状态下不开启新的 Turn。清理监听器全部返回后才执行 `Loop End`，Runtime 以 `run()` 正常返回、报告 `run_id` 匹配且 `cleanup.safe_to_release` 为真的结果作为 Run 回收条件。
