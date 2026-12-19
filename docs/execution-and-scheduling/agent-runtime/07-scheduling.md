# AgentRuntime 设计：调度、Followup、Abort 与 Dispose

> **当前 Runtime V2** 以 [会话排队与互斥](../../session-state.md) 为准。下文保留早期设计供对照。当前没有独立的 Followup 队列。State 原子领取队首，Runtime 在会话串行区内安装 Run。立即启动的首项返回 `Started`，等待中的输入返回 `Queued`。Loop 写入后才确认消费，未写入的后续项保留原位，Compact 命令在 Run 安全退出前不可领取。取消不释放占用。

> 本文是 [AgentRuntime 详细设计 V1.3](../agent-runtime-design.md) 的一部分，包含原设计文档的第 8 章。各章内容原样保留，章节编号沿用拆分前的设计文档。

普通 HTTP Prompt 不再由客户端的 `queued` 标记选择执行时机。Runtime 统一交给 State 排队；Run 仍接受输入时，由 State 按队首顺序、主体和配置决定能否在下一次上下文收集时插入。已经发出的模型请求不会被改写。

## 8. 调度：单实例串行、Followup、Abort、Dispose

### 8.1 RunWorker：单实例唯一写入者

> **V2 差异**：worker 在 `AgentInstance::new` 中创建并常驻，用 `Notify` 等待输入；`InstanceState` 没有 `worker_active` / `worker` 字段，退出由实例 `Closed`、`fault` 或弱引用失效驱动。V1.3 的“空即退出、按需拉起”尚未实现，见 §16.3。以下描述为 V1.3 基线。

一个实例在任意时刻最多一个 worker 任务。`ensure_worker` 在状态锁内判断 `worker_active`，为 false 时置 true 并 spawn，保证并发 `runAgent` 不会 spawn 出两个 worker。

**worker 的作用域是单个 `AgentInstance`**：它串行化的是同一实例的 Run，不控制跨实例的并发。不同 Session 的实例各有自己的 worker，彼此并行执行；Runtime 没有全局 Run 并发池，也没有“Run 锁”。实例数量的上限是独立的 `RuntimeConfig.max_instances`，超限直接返回 `InstanceLimit`，不排队。

```rust
fn ensure_worker(inst: &Arc<AgentInstance>) {
    let mut s = inst.state.lock();
    if s.worker_active || s.lifecycle != InstanceLifecycle::Active || s.fault.is_some() { return; }
    s.worker_active = true;
    s.worker = Some(tokio::spawn(run_worker(inst.clone())));
}
```

worker 退出条件只有三个：队列为空（`stop_worker` 置 `worker_active = false` 后返回）；实例进入 `Closing` 且未开启排空（立即取消队列并退出）；worker 观察到 `Faulted`。Graceful 关闭会开启排空，worker 消费完队列后才退出。退出前把 `worker` 句柄置空。

worker 不在空队列上常驻等待，**空即退出、按需重新拉起**：`followup` 在状态锁内压入输入并检查 `worker_active`，为 false 就置 true 并 `spawn`；worker 只在锁内确认队列为空后才置 `worker_active = false` 并返回。两者共用同一把锁，因此不会出现“worker 刚判空返回、输入刚入队却没人消费”的丢唤醒，也不需要通知对象或超时轮询。

监督职责在此收敛为三点：

1. **panic 隔离。** 两级 `JoinHandle`：worker 的句柄由实例持有，`dispose` 时 join；每次 Run 的 `run()` 再包一层子任务，Runtime 观测它的 `JoinError`。Loop panic 只影响这一次 Run——该输入按 `NotProcessed(Faulted)` 结算、实例置 `fault`，worker 继续存活；只有 worker 自身 panic 才表现为实例级 `JoinError`。
2. **不悬挂等待者。** 每个 `SubmissionId` 最终都会写入 `settled_reports`（或 `report_waiters` 被显式唤醒为实例故障）；`dispose` 无法在超时内 join 时返回 `CleanupTimeout`，等待者收到明确的未完成状态。
3. **迟到结果隔离。** worker 只会拿到自己从队列取出的 `ActiveRun`；`LoopReport` 的身份字段（含 `run_id`）与当前 `ActiveRun` / 实例不匹配时按 `StaleReport` 丢弃并置 `fault`，不污染已结算的事实。

### 8.2 Followup：同实例的下一条输入

```mermaid
sequenceDiagram
    participant H as Host
    participant R as AgentRuntime
    participant I as AgentInstance
    participant F as LoopFactory
    participant D as LoopHandle
    H->>R: runAgent(同 sessionId, prompt2, 相同 agentOptions)
    R->>R: 命中 Live 实例，规范化配置一致
    R->>I: followup(prompt2)
    I-->>R: Queued(position)
    R-->>H: RunAgentReceipt
    Note over I: Run 1 运行中，输入按 FIFO 排队
    D-->>I: LoopReport 1（cleanup 无失败）
    I->>I: 折算 RunReport 1、写入终态、唤醒等待者
    I->>F: create(LoopInput 2)
    I->>D: run()（新的句柄，新 RunId）
    D-->>I: LoopReport 2
```

- Followup 不引入新概念：它就是"同 `sessionId` 再调一次 `runAgent`"。实例命中即复用，`AgentContext` 不变，`RunId` 与 `SubmissionId` 各自新分配。
- 名字澄清：V1.3 的 `followup()` 是实例的**接纳方法**（V2 落地为 `accept_input`）；首次输入与后续输入都走它。业务语义上的"Followup"特指同一实例的后续输入。同名但不同层，读的时候按上下文区分。
- 同一队列内严格按受理顺序串行；插队不是第二套队列规则，而是“这条输入不等待当前 Run 结束”的调度语义（见 §8.2.1）。
- 队列上限由 `RuntimeConfig.max_pending_inputs` 控制（排队队列与插队队列各自受限）；满时拒绝**新**输入，不丢已有输入。
- 当前 Run 没有安全退出（`safe_exit == false`）或实例已 `Closing` 时，队列输入不再启动，统一按 `NotProcessed(...)` 结算并通知等待者；`CancelledBeforeStart` 只用于“已预建 Pending 但未进入 Loop”的那一条输入。
- 同一实例的 Run 之间不合并上下文、不共享取消令牌、不共享 RunId；唯一共享的是 `AgentContext` 与 Runtime 注入的同一个 `LoopFactory`，每个 Run 的 `LoopHandle` 各自独立。

### 8.2.1 插队（Steering）

插队输入表达“不要再排队了，这条消息现在就要看到”。它由请求上的 `steer`（`None` 按插队）选择队列，生命周期只有两段：

```mermaid
sequenceDiagram
    participant H as Host
    participant I as AgentInstance
    participant L as Loop
    participant C as ContextAttachments
    H->>I: runAgent(steer = true)，Run 1 运行中
    I->>I: 入插队队列，回执 Queued
    L->>C: 每轮发布 LoopStageEvent（TurnStart）
    C->>I: 发布 context/attachments waterfall
    I-->>C: 一次性出队，转成 Steer 附件
    C->>C: 序列化并写入会话
    L->>L: 从会话重新装配本轮请求
    Note over I: Run 1 结束仍有残留插队输入
    I->>I: 第一条转入排队队列，触发 Run 2
    L->>L: Run 2 装配时注入剩余插队输入
```

- **出队时机**：Loop 每轮发布 `LoopStageEvent` 的阶段通知；上下文插件后续改为订阅该事件（`TurnStart` 阶段）后发布 `context/attachments` waterfall。Runtime 注册的监听器按 `session_id` 找到实例，把插队队列一次性取出并转成 `steer` 文本附件；附件写入会话由上下文插件的注入入口统一完成，运行时在启动时为 `steer` 登记序列化服务，Loop 完全不参与，也不认识插队语义。
- **请求可见性**：有会话服务时，Loop 每轮以会话为准重新装配请求（会话是对话的唯一来源），所以上下文插件写入的插队消息在本 Run 的下一轮立即可见；没有会话服务时退回「首轮快照 + 本 Run 产生的消息」。
- **残留处理**：`run()` 返回结算时，插队队列的第一条转入排队队列（按受理序号插入），负责触发下一轮 Run；其余留在这条 Run 的装配阶段注入。只有第一条转移，是因为只有它需要作为下一轮的 `prompt`。
- **回执身份**：每条插队输入仍有独立 `SubmissionId`。被消费的输入没有自己的 Run，终态借用消费它的那次 Run 的报告（`consumed_steers` 记录），因此 `wait(submission_id)` 不会挂住。
- **第二个来源**：插队队列除了用户输入，还接收后台任务的终态通知。Runtime 订阅 `task.notification`，把通知组装成用户侧文本后按同一路径受理（运行中入队、空闲时以新 Run 唤醒），细节与丢弃规则见[任务通知注入](15-task-notification-injection.md)。

| 前一 Run 的退出结果 | 队列处理 |
|---|---|
| `Completed` | 继续按受理顺序；残留插队输入的第一条转入排队队列触发下一轮 |
| `Stopped(StopReason)` | 继续按受理顺序。预算是按 Run 计的，停止只结束本次 Run，不禁止后续输入 |
| `Interrupted` 或已受理 Abort | 继续按受理顺序。Abort 只结束当前 Run，队首输入以新的 Run 继续执行 |
| `Failed` | 不继续；队列输入按 `NotProcessed(Failed { run_id, errors })` 结算，并保留失败原因 |
| `safe_exit == false` | 不继续；实例置 `fault`，队列输入按 `NotProcessed(Faulted)` 结算 |
| 实例 `Closing` | 不继续；队列输入按 `NotProcessed(Closing)` 结算 |

上表的“不继续”由 `finish_run` 在结算时一次完成：先按对应原因把队列输入写入终态，再让 worker 在锁内判空退出。这样 worker 的循环条件仍然只需要“队列空 / 停止排空 / fault”三条。

### 8.3 Abort

定向请求只调用 `abort_run`。V2 非定向 HTTP 请求直接交给 `SessionStateApi::abort`。State 在会话锁内选定本次执行并鉴权，在锁外触发令牌，不撤销 Pending 项。命令由执行插件自行响应，不需要 Agent 实例。下图展示命中 Run 的路径：

```mermaid
sequenceDiagram
    participant H as SessionController
    participant S as SessionState
    participant R as Runtime Worker
    participant I as AgentInstance
    participant D as LoopHandle
    H->>S: abort(sessionId)
    S->>S: 选定已领取的 Run，触发其取消令牌
    S-->>H: 命中本次执行
    R->>I: 监听到取消，按本次 RunId 请求中断
    I->>I: abort_requested = true；只作用于当前 Run，不动队列
    I->>D: 已运行且首次中断时调用 abort()
    D-->>R: run() 返回实际 LoopReport
    R->>I: 按报告与清理结果结算
    I->>I: 折算后再回收 ActiveRun；队列非空则启动新 Run，否则派生 Idle
```

```rust
pub enum AbortDisposition { Accepted, AlreadyInterrupting, NotRunning, StaleRun }
pub struct AbortReceipt { pub instance_id: AgentInstanceId, pub run_id: Option<RunId>, pub disposition: AbortDisposition }
```

| 时刻 | 行为 |
|---|---|
| Run 已预留但 worker 未取到 | 置 `abort_requested`，触发令牌；worker 在调用 `create` / `run()` 前检查，按 `CancelledBeforeStart` 结算，不产生 Run |
| Run 已进入 Loop | `handle.abort()` + 令牌双发；以 Loop 的实际收尾为准 |
| Run 已进入 Finishing | Runtime 的定向中断返回 `NotRunning`。普通 Abort 至 Idle 前仍可命中旧令牌，但不会改写已有报告或尝试取消下一项 |
| 队列中的输入 | 不属于当前 Run，Abort 不取消它们；当前 Run 结算后按 FIFO 继续启动 |
| Abort 期间的新 `runAgent` | 正常受理并排队（`Queued`）；当前 Run 结算后进入下一次 Run，不因中断被拒 |
| 无活动 Run | HTTP 只对已领取的命令请求取消，命令安全退出前仍阻挡后继；无命令时不预置取消状态 |
| 指定旧 RunId（句柄侧 `abort_run`） | `StaleRun`，不得重定向到当前 Run |
| `Closing` / `Closed` | `Closing` / `Disposed`，由关闭流程统一处理 |

`AbortDisposition::Accepted` 只代表"已登记并派发取消"，不代表已经退出。等待实际结果必须用 `wait_run(run_id)` 或 `wait(submission_id)`。Runtime 接受过 Abort 与 Loop 的真实结果是两条独立事实：前者只结束当前 Run 的调度，后者决定 `RunReport.outcome`，不互相改写，也都不波及排队输入。

**Abort 与 Dispose 的队列语义相反**：Abort 只停当前 Run，队列继续；Dispose 关闭实例，取消排队输入。这是刻意保留的差异——"停一下"和"关掉"不是同一个动作。

被取消的 Run 结束后，队首输入启动的是一次**全新的 Run**：新的 `RunId`、新 `create` 出来的 `LoopHandle` 与 `LoopContext`，不继承被取消 Run 的任何运行状态（不共享取消令牌、不共享 Turn 计数）。`AgentContext` 与 `AgentInstance` 不变，所以下一次 Run 仍复用同一实例与会话。

### 8.4 Dispose

```mermaid
flowchart TD
    A["dispose(sessionId)"] --> B{"实例存在且代际匹配?"}
    B -->|否| Z["NotFound / StaleInstance"]
    B -->|是| C["lifecycle = Closing，拒绝新输入"]
    C --> D["结算当前 Run：Pending 直接取消，Running 发协作取消"]
    D --> E["取消并结算两条队列中的输入"]
    E --> F{"worker 已 join 且 LoopReport 已折算?"}
    F -->|否，超时| K["保持 Closing，返回 CleanupTimeout"]
    F -->|是| G["按代次比对后移除映射（compare-and-remove）"]
    G --> H["lifecycle = Closed，发布 Disposed"]
    H --> I["唤醒 dispose 等待者"]
```

每条输入按 `SubmissionId` 只结算一次：若 `active` 已是 `Pending`，它对应的队首输入在“结算当前 Run”这一步已处理，后续“取消排队输入”必须跳过它，避免同一输入出现两个终态。

Dispose 与 Abort 的区别：Dispose 关闭实例、移出映射、释放实例级资源；它**不**卸载会话、不删除会话数据、不影响会话插件内存。重复 `dispose` 复用同一完成等待（`OnceCell` 语义），不重复释放。Dispose 后旧 `AgentHandle` 只能读取未过期的历史终态，不能控制新实例。

### 8.5 Runtime Shutdown

```rust
pub enum RuntimeLifecycle { Open, Closing, Closed }
pub enum ShutdownMode { Graceful, AbortActive }
```

1. 原子切换门禁 `Open → Closing`：拒绝新建实例与新的 `runAgent`；创建中的请求要么在门禁关闭前完成发布，要么在发布点被拒绝。
2. `Graceful`：已接纳的输入继续排空。实例进入 `Closing` 时带上排空标记：入口立即关闭（新 `runAgent` 被拒绝），worker 按 FIFO 消费完队列后才退出并收敛为 `Closed`。
3. `AbortActive`：不开启排空。先结算当前 Run（Pending 直接取消、Running 发协作取消），再取消排队输入，按 `SubmissionId` 去重后进入清理。
4. 并发对所有实例发起关闭，等待每个实例 `Closed`。
5. 全部清理完成后发布 `Closed`；超时返回 `CleanupTimeout` 并保持 `Closing`，不谎报资源已释放。重复 Shutdown 继续等待同一完成，不重新开放入口。

Shutdown 不是“对每个实例批量 dispose”：`dispose` 面向单个实例，直接取消排队输入；`shutdown` 面向整个 Runtime，先关门禁再逐个实例收敛，且 `Graceful` 会先排空队列。只有 `AbortActive` 才表现为“批量取消后关闭”。两者的共同点是都不触碰会话——会话插件的内存对象与落盘数据由它自己管理。
