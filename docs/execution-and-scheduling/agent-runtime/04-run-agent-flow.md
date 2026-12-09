# AgentRuntime 设计：runAgent 四步执行流程

> 本文是 [AgentRuntime 详细设计 V1.3](../agent-runtime-design.md) 的一部分，包含原设计文档的第 5 章。各章内容原样保留，章节编号沿用拆分前的设计文档。

## 5. `runAgent` 四步执行流程

```mermaid
sequenceDiagram
    autonumber
    participant H as Host
    participant R as AgentRuntime
    participant G as AgentRegistry
    participant F as AgentFactory
    participant S as 会话插件
    participant I as AgentInstance / RunWorker
    participant LF as LoopFactory
    participant LH as LoopHandle
    H->>R: runAgent(sessionId, prompt, agentOptions)
    R->>R: 校验与配置规范化
    R->>G: ① 查找或预留实例
    alt 实例不存在
        G-->>R: 共享创建 future（本请求发起）
    else 实例已存在
        G-->>R: Live 实例
    end
    R->>S: ② querySession(sessionId)
    S-->>R: SessionData?（exists / in_memory）
    alt 不存在（仅创建者路径）
        R->>S: createSession(sessionId)
    else 存在但未加载
        R->>S: resumeSession(sessionId)
    else 已在内存
        R->>R: 直接复用，无需加载
    end
    S-->>R: 会话可用（SessionData）
    R->>G: ③ 发布 Live（map sessionId → instance）
    R->>I: ④ 提交本次输入
    alt 实例空闲
        I-->>R: Started(runId)
    else 实例运行中
        I-->>R: Queued(position)
    end
    R-->>H: RunAgentReceipt
    I->>LF: create(LoopInput)
    LF-->>I: LoopHandle
    I->>LH: run()
    LH-->>I: LoopReport
    I->>I: 折算 RunReport、结算、回收 ActiveRun、唤醒等待者
```

四步的顺序是设计约束，不是实现细节。各阶段涉及的数据结构见 §15.4 与 §15.5。**先有实例，才有会话准备的归属；先有会话，才能发布实例；实例发布后才允许接纳输入与执行**。会话准备失败时，未发布的实例直接回收，不进入映射，也不调用 Loop。

> **V2 创建者路径的顺序**：先 `prepare_session`，成功后才构造并发布 `AgentInstance`；会话准备仍归属创建占位，失败时撤销占位、不产生实例。四步的语义（实例归属 → 会话 → 发布 → 受理）不变，差异见 §16.3。

### 5.1 第一步：构建 AgentInstance（不存在则创建，存在则复用）

```rust
// 泛型参数 H: LoopHandle + 'static 从略；键是 SessionId。
pub fn acquire_instance<H, F>(
    registry_handle: &AgentRegistryHandle<H>,
    session_id: &SessionId,
    request: &RunAgentRequest,
    max_instances: usize,
    make_future: F,
) -> Result<InstanceAcquisition<H>, AgentError>
where
    F: FnOnce(CreationTokens) -> CreationFuture<H>;

pub enum InstanceAcquisition<H> {
    /// 命中已发布实例：直接复用，不重建上下文。
    Live(Arc<AgentInstance<H>>),
    /// 同一会话已有创建 future：等待同一份结果。
    Join(Arc<CreationSlot<H>>),
    /// 本请求发起创建：由它提供创建 future。
    Create(Arc<CreationSlot<H>>),
}

struct CreationSlot<H> {
    agent_options: AgentOptions,
    tokens: CreationTokens,                       // generation + aborted / closed / shutdown
    result: CreationFuture<H>,                    // Shared<BoxFuture<Result<(Instance, Receipt), AgentError>>>
    task: Mutex<Option<JoinHandle<()>>>,          // 无条件轮询 result 的守卫任务
}
```

`InstanceAcquisition` 表达的是**本请求在“按会话共享的创建”里的角色**：

| 变体 | 含义 | 调用方接下来做什么 |
|---|---|---|
| `Live` | 实例早已发布 | 派发准入 waterfall 合并配置，再做会话准备并复用 |
| `Join` | 别人正在创建 | 在锁外 await 同一个 `result`；成功拿同一实例，失败透传同一错误；随后按 `current = 创建者配置` 走一次准入 |
| `Create` | 本请求发起创建 | 提供创建 future；future 负责准备会话、以 `current = None` 走一次准入、构造实例、受理**本请求**的输入并发布 |

1. 在注册表短临界区内查已发布实例与进行中的创建。
2. 命中 `entries`：返回 `InstanceAcquisition::Live`；调用方随后派发准入 waterfall，配置差异由合并规则处理。
3. 命中 `creating`：返回 `InstanceAcquisition::Join`（只按会话匹配，配置差异不再拒绝）。等待在锁外进行，不占注册表锁。
4. 未命中：分配 `generation` 与三条取消令牌，调用 `make_future` 构造共享 future，插入 `creating`，并 spawn 一个只 await `result` 的守卫任务，返回 `Create(slot)`。
5. future 的正文：准备会话（受 `creation_timeout` 与三条取消令牌约束）→ 构造实例 → 受理创建者输入 → 在同一把锁内校验代次与 Runtime 门禁，成功后 `creating` 移除、`entries` 插入。
6. 失败、取消或超时：future 返回稳定错误码，并在返回前撤回仍属于自己的注册表项（代次不符说明已被接管，不再触碰）。

`Live` 之外的并发创建被收敛成**同一个 future**：创建者任务被丢弃时由 `aborted` 令牌触发 `CreationInterrupted`；会话被 dispose 时由 `closed` 触发 `ClosingDuringCreation`；Runtime 退役时由 `shutdown` 触发 `RuntimeClosed`。守卫任务保证 future 即使没有等待者也会被轮询，避免取消后注册表项残留。

容量按 `entries.len() + creating.len()` 统计，进行中的创建与在册实例一样占名额。对外映射只暴露 `entries`：`get` / `list` 看不到创建中的会话。

### 5.2 第二步：查询会话，存在则恢复、不存在则创建

会话插件端口拆成三个动作：一个只读查询，两个改变会话内存状态的操作。Runtime 先查询存在性，再决定调用哪一个，而不是把"创建或恢复"揉成一个接口。

```rust
// core-services 用 `fn ... -> impl Future<Output = ...> + Send` 表达异步；这里写成 `async fn` 便于阅读。
pub trait SessionDelegate: Send + Sync {
    /// 只查询存在性：不加载数据，不创建会话，不改变会话状态。
    /// 返回 `None` 表示不存在；`Some(SessionData)` 携带 exists / in_memory。
    async fn query_session(&self, input: SessionQueryInput)
        -> Result<Option<SessionData>, SessionDelegateError>;

    /// 恢复已存在的会话：把落盘数据加载到会话插件**自己的内存**。
    /// 已在内存时直接复用，不重复读盘。
    async fn resume_session(&self, input: SessionResumeInput)
        -> Result<SessionData, SessionDelegateError>;

    /// 创建新会话：在会话插件内存中建立会话，初始化由会话侧策略决定。
    /// 已存在时返回 AlreadyExists，由调用方回退到恢复。
    async fn create_session(&self, input: SessionCreateInput)
        -> Result<SessionData, SessionDelegateError>;
}

pub struct SessionData {
    pub session_id: SessionId,
    pub exists: bool,     // 记录仍存在；Runtime 会校验返回标识与查询一致
    pub in_memory: bool,  // 已加载到会话插件内存，可跳过恢复
}
```

`create_session` 不携带 Agent 侧属性：会话工作区、标题、初始 metadata 等由会话管理侧的创建配置决定，Runtime 不注入，避免同一份配置在 Agent 与会话两边各存一份。

第二步在 Runtime 侧只是一段**按表分支**的私有逻辑（V2 落在 `v2/runtime/session.rs::prepare_session`），不是新端口、也不需要再抽象一层：先调用 `query_session`，再按下表选择 `resume_session` 或 `create_session`，最后把 `SessionDelegateError` 翻译成 `AgentError`。`query_session` 自身的失败统一映射为 `SessionUnavailable`；`create_session` 的 `AlreadyExists` 回退一次 `resume_session`，其余失败映射为 `SessionCreateFailed`；`resume_session` 的 `NotFound` 映射 `SessionNotFound`，其余失败映射为 `SessionLoadFailed`，不做自动补建。

| 本次是否创建实例 | 查询结果 | 动作 | 失败映射 |
|---|---|---|---|
| 是（创建者路径） | `Some(SessionData { in_memory: true, .. })` | 直接可用，跳过 create/resume | — |
| 是 | `Some(SessionData { in_memory: false, .. })` | `resume_session` | `SessionLoadFailed`；`NotFound` → `SessionNotFound` |
| 是 | `None`（或 `exists == false`） | `create_session` | `SessionCreateFailed`；`AlreadyExists` 时回退一次 `resume_session` |
| 否（复用已有实例） | `Some(SessionData { in_memory: true, .. })` | 直接可用 | — |
| 否 | `Some(SessionData { in_memory: false, .. })` | `resume_session` | `SessionLoadFailed`；`NotFound` → `SessionNotFound` |
| 否 | `None` | 拒绝 | `SessionNotFound`（不静默新建） |

这一步是全设计的边界点，四条约束必须同时成立：

1. **加载目标是会话插件，不是 Runtime。** Runtime 不接收、不缓存、不复制会话历史；`AgentContext` 里也没有会话历史字段。Runtime 只拿到"会话可用"这一事实，即 `Option<SessionData>` 的 `exists` / `in_memory`。
2. **每轮 `runAgent` 都查询，即使实例已存在。** 实例存在只说明 Runtime 有实例，不代表会话仍在内存（会话插件可能按容量策略驱逐过内存对象）。查询是廉价只读调用；`in_memory == true` 命中时不再触发 create/resume。
3. **存在则恢复、不存在则创建，两个动作语义不合并。** 恢复假定数据已存在，不负责补建；创建假定数据缺失，不做隐式恢复。合并接口会让"会话是否已存在"这一事实被隐藏在实现里，Runtime 也就无法区分"新会话"与"恢复会话"。
4. **竞态由一次回退收敛，串行化责任在会话插件。** 同一 `sessionId` 的并发 create/resume 必须由会话插件串行化；Runtime 只对 `create_session` 的 `AlreadyExists` 做一次 `resume_session` 回退，绝不无限重试。`resume_session` 返回 `NotFound` 时不自动补建，统一按 `SessionNotFound` 上抛，避免"恢复失败就悄悄新建"造成会话身份漂移。

失败处理：新建实例路径失败时撤销共享创建项（V2 此时尚未构造实例），允许下一次重试；复用已有实例路径只让本次请求失败，实例与映射保持原样。Runtime 不因为一次会话准备失败就销毁一个已有实例——会话插件可能只是暂时不可用。

Runtime 不调用会话的保存、flush 或事务接口。最后一个 Turn 之后的持久化时机由 Loop 与会话插件的契约决定，不在本设计承诺。

### 5.3 第三步：维护实例注册表与进行中的创建

```rust
// V2 没有独立的 publish / remove 方法，两者都在注册表锁内的短临界区完成：
// 发布（创建 future 正文）：
//   registry.creating.remove(session_id);
//   registry.entries.insert(session_id, instance.clone());
// 摘除（AgentHandle::dispose / AgentRuntimeController::dispose）：
//   仅当 entries[session_id] 仍是同一个 Arc 时才 remove（compare-and-remove）。
```

- 发布是**同一把锁内的一次替换**：`creating` 项移除、`entries` 插入，等待同一 future 的请求共享同一实例。发布前校验代次与 Runtime 门禁，代次不符说明会话已被接管，不再发布。
- 创建期间会话被 `dispose` 或 Runtime 退役：对应取消令牌触发 future 以 `ClosingDuringCreation` / `RuntimeClosed` 结束，等待者收到同一错误，注册表里不留下实例。
- 映射对外只暴露已发布实例：`get` / `list` 看不到创建中的会话。
- 移除按代际校验：V2 在 `dispose` / `AgentHandle::dispose` 内做一次 **compare-and-remove**——锁内先比对条目里的 `Arc::ptr_eq`，相等才删。同一会话的实例**前后代际不会并存**：新实例只在前一实例移出映射后才能创建。这条校验防的是**重复或迟到的清理动作**——例如 A 已摘除、同 `SessionId` 已建立新实例 B 之后，A 的一次迟到清理回调再次执行 removal；此时若按 `sessionId` 直接删，就会把 B 删掉。所以删除必须带代际比对，且动作本身要幂等。
- 容量按 `entries.len() + creating.len()` 预检；进行中的创建同样占名额，满则 `InstanceLimit`。

映射不是缓存。它只回答"这个 `SessionId` 现在有没有活体实例"；会话是否存在、是否能恢复，由会话插件回答。两个问题分开，才不会出现 Runtime 持有陈旧会话视图的问题。

### 5.4 第四步：`runLoop(agentContext)` → `create` + `run()`

Loop V5 把"一次 Run"拆成两个动作：`LoopFactory::create(LoopInput)` 只准备、不执行；`LoopHandle::run()` 是唯一执行入口，返回 `LoopReport`。Runtime 的语义入口仍是 `runLoop(agentContext)`，落地为这两步加一次折算。

```rust
pub(crate) struct RunInput {
    pub run_id: RunId,
    pub submission_id: SubmissionId,
    pub prompt: Prompt,
    pub cancellation: CancellationToken,
}

/// 把实例上下文与本次输入拼成 Loop 的入口参数。纯函数：无锁、无 IO。
pub(crate) fn build_loop_input(ctx: &AgentCtx, input: &RunInput) -> LoopInput {
    LoopInput {
        runtime_id: ctx.identity.runtime_id.clone(),
        session_id: ctx.identity.session_id.clone(),
        agent_instance_id: ctx.identity.agent_instance_id.clone(),
        submission_id: input.submission_id.clone(),
        run_id: input.run_id.clone(),
        prompt: input.prompt.clone(),
        agent_context: ctx.clone(),             // 同一实例 Arc，跨 Run 稳定
        cancellation: input.cancellation.clone(),
    }
}
```

调用关系是 `runLoop(agentContext)`：`AgentContext` 是实例身份与配置，跨 Run 不变；`RunInput` 是本次输入、本次 `RunId`、本次取消令牌，只活一次；`LoopInput` 是二者在接缝处的合并结果，只用于 `create`。把 `prompt` 放进 `AgentContext` 会让共享 `Arc` 每轮重建，并让"实例"与"输入"两个生命周期纠缠，因此不做。

入口本身是异步的，但 `runAgent` **不等待它返回**。第四步实际做两件事：

1. 把输入交给实例：分配/预留 RunId（空闲时）或入队（运行中），返回回执。
2. 由实例的 RunWorker 串行消费输入，每次消费时以同一个 `AgentContext` 完成 `create → run() → 折算`。

> **V2 命名与 worker 模型**：实例的受理方法在 V2 中是 `AgentInstance::accept_input`（V1.3 概念名 `followup`，见 §16.2）；worker 在实例构造时创建并常驻，用 `Notify` 等待输入，不按需拉起（见 §16.3）。下文伪代码沿用 V1.3 的按需模型描述调度语义。

```rust
impl AgentInstance {
    pub fn followup(&self, prompt: Prompt) -> Result<RunAgentReceipt, AgentError>;
}

async fn run_worker(inst: Arc<AgentInstance>) {
    loop {
        // 取队首；队列为空则标记 worker_active = false 并退出，避免空转。
        let Some(input) = inst.take_next() else { inst.stop_worker(); return; };
        // 若 active_run 已是 Pending 且受理过 abort，这条输入不再进入 Loop。
        if inst.pending_aborted(&input) {
            inst.settle_cancelled(input);   // 未进入 Loop 的输入也要有终态
            continue;
        }
        let run = inst.begin_run(&input);                    // 复用 Pending 或新建；create 成功后进入 Running
        let exit = inst.run_once(&run, &input).await;        // create → run() → fold
        inst.finish_run(run, exit);                          // Finishing → 结算
        // 队列空、实例停止排空、或已置 fault 时都退出；不能只判空。
        if !inst.has_pending() || inst.should_stop_worker() { inst.stop_worker(); return; }
    }
}

impl AgentInstance {
    /// 一次 Run 的全部执行动作，返回结算所需的 RunExit（定义见 §7.1）。
    async fn run_once(&self, run: &ActiveRun, input: &RunInput) -> RunExit {
        let loop_input = build_loop_input(&self.agent_context, input);
        let handle = match self.loop_factory.create(loop_input).await {
            Ok(handle) => handle,
            Err(err) => return RunExit::StartFailed(err),    // 未进入 Loop，不产生 RunReport
        };
        self.bind_handle(run, &handle);                      // 写入 ActiveRun.loop_handle

        // 每个 Run 独立子任务：run() panic 变成 JoinError，worker 不被带走。
        let task = tokio::spawn({
            let handle = handle.clone();
            async move { handle.run().await }
        });
        match task.await {
            Ok(report) => match fold_loop_report(report, run) {
                Some(report) => RunExit::Report(report),
                None => RunExit::Unsafe(LateResult),         // RunId 不匹配，按迟到结果处理
            },
            Err(join) => RunExit::Unsafe(WorkerPanic(join)),
        }
    }
}
```

```mermaid
sequenceDiagram
    autonumber
    participant H as Host
    participant R as AgentRuntime
    participant I as AgentInstance 状态锁+PendingInputs
    participant D as RunWorker 唯一执行者
    participant LF as LoopFactory
    participant LH as LoopHandle
    H->>R: runAgent(sessionId, prompt, agentOptions)
    R->>I: followup(prompt)
    Note over I: 锁内短动作：校验状态与容量<br/>分配 SubmissionId
    alt 实例空闲（无活动 Run、worker 未运行）
        I->>I: 预留 RunId；worker_active = true
        I-->>R: Started(runId)
        I->>D: spawn（worker 未运行则拉起）
    else 实例运行中
        I->>I: 压入队尾，记录 position
        I-->>R: Queued(position)
    end
    R-->>H: RunAgentReceipt（立即返回，不等结果）
    loop 直到队列为空或实例关闭
        D->>I: take_next（锁内取队首）
        alt 队列为空
            I-->>D: None
            D->>I: worker_active = false，退出
        else 取到输入，但启动前已 abort
            D->>I: 结算 CancelledBeforeStart（不调 Loop）
        else 正常启动
            D->>I: begin_run → ActiveRun（Pending → Running）
            D->>LF: create(LoopInput)
            LF-->>D: LoopHandle
            D->>LH: run()
            LH-->>D: LoopReport
            D->>I: finish_run（折算 RunReport、终态、唤醒等待者）
        end
    end
    H->>I: handle.wait(submissionId)
    I-->>H: SubmissionReport
```

**容量不是调用参数**：受理入口不接收 `capacity`。上限由实例持有：V2 直接读 `AgentInstance.runtime_config.max_pending_inputs`（V1.3 设计为创建时固化字段）。这样同一实例的容量不会因调用方、调用次数而漂移，单次请求也无法绕过上限。

与 `run_worker` 成对的是 `followup`：前者是唯一执行者，后者是唯一登记入口。

| 方法 | 角色 | 在锁内做什么 | 不做什么 |
|---|---|---|---|
| `followup(prompt)` | 登记入口：接纳一条输入 | 校验生命周期与故障、校验队列容量、分配 `SubmissionId`、空闲时创建 `ActiveRun(Pending)` 并分配 `RunId`、入队、必要时拉起 worker、生成回执 | 不调用 Loop、不执行、不等待结果 |
| `run_worker(inst)` | 唯一执行者：按顺序执行 | 取队首、复用或新建 `ActiveRun`、`create` + `run()`、折算与写完成记录 | 不接纳输入、不做容量判断 |

`followup` 返回的 `Started` / `Queued` 只描述“输入被怎么排”，不代表结果；真正的执行全部发生在 `run_worker` 里。一个实例只有一个 worker，所以“同一时刻最多一个 Run”和 FIFO 是结构保证，不依赖调用方自觉。

**注意排队发生在哪一层**：不论实例是否空闲，输入都会进入该实例的队列——`steer` 为真且实例正在运行时进入插队队列，其余进入排队队列；`Started` 与 `Queued` 的差别只是**是否已经为这条输入建好 `Pending` 状态的 `ActiveRun`**，不是“入不入队”。实例是否存在由第一步的 `InstanceAcquisition` 决定（`Live` / `Create` / `Join`），与 `followup` 无关。容量判断也只有一层：两条队列各自以 `RuntimeConfig.max_pending_inputs` 为上限，满了返回 `QueueFull`。

| 第四步的边界情况 | 行为 |
|---|---|
| 实例空闲 | 创建 `ActiveRun(Pending)`（RunId + 取消令牌）放入 `active_run`，回执 `Started`；worker 立即消费 |
| 实例运行中 | 入队并回执 `Queued`；worker 在当前 Run 结算后才取队首 |
| 入队时已 `Closing` | 拒绝，`Closing` |
| 队列已满 | 拒绝，`QueueFull`；已有输入不丢弃 |
| `ActiveRun` 仍为 `Pending` 时 abort | 不调用 Loop，按 `CancelledBeforeStart` 结算；不影响其他排队输入 |
| `create` 失败 | 该输入按 `NotProcessed(StartFailed)` 结算；实例保持 `Active`，可继续接输入 |
| `run()` 返回 `Failed` | 归集为 `RunReport` 的失败终态，实例不静默续跑 |
| `run()` panic / 报告身份不匹配 | 实例置 `fault`（不作为状态发布），当前输入按 `NotProcessed(Faulted)` 结算 |
| `RunReport` 表明清理未完成 | 实例置 `fault`，拒绝新输入，等待 `dispose` 收敛 |

### 5.5 四步的失败与并发矩阵

| 失败点 | 映射状态 | 实例 | 等待者 | 可重试 |
|---|---|---|---|---|
| 入参校验失败 | 未创建 | 不变 | 无 | 是 |
| 创建被中断（`CreationInterrupted`；V1.3 的构造失败在 V2 中不存在） | 占位移除 | 未发布实例被丢弃 | 收到同一错误 | 是 |
| 查询会话失败 | 占位移除、未构造实例 | 未发布 | 收到 `SessionUnavailable` | 是 |
| 创建会话失败（新实例） | 占位移除、未构造实例 | 未发布 | 收到 `SessionCreateFailed` | 是 |
| 恢复会话失败（新实例） | 占位移除、未构造实例 | 未发布 | 收到 `SessionLoadFailed` | 是 |
| 会话不存在（复用已发布实例） | 映射不变 | 保持 Active | 收到 `SessionNotFound` | 需换 `sessionId` |
| 发布前开始关闭 | 共享创建项被移除 | 未发布实例被丢弃 | 收到 `ClosingDuringCreation` / `RuntimeClosed` | 否 |
| 入队 `QueueFull` | 映射不变 | 保持原状 | 无 | 稍后重试 |
| `create` 失败 | 实例 Active | 实例不置 fault | 该输入 `NotProcessed(StartFailed)` | 视原因 |
| `run()` panic / 报告不可信 | 实例 Faulted | 置 `fault`，拒绝新输入 | 该输入 `NotProcessed(Faulted)` | 否，需 `dispose` |

并发要点：不同 Session 的 `runAgent` 完全并行，各自独立占位、独立加载、独立运行；同一 Session 的并发 `runAgent` 在创建阶段收敛为一个实例，在运行阶段收敛为一个 FIFO 队列。Runtime 没有全局串行点，只有注册表的短临界区和每个实例自己的 `Mutex<InstanceState>`。
