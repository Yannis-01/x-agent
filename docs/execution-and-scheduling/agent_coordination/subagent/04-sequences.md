# Agent协同 · 子代理设计：核心时序图与异常场景

> 本文是 [Agent协同 · 子代理（Subagent）设计](../subagent.md) 的一部分，包含原设计文档的第 3.1.6.3 节的「5.1」至「7. 异常场景设计」。各章内容原样保留，章节编号沿用拆分前的设计文档。

### 5.1 核心时序图——后台子代理派发→执行→通知→父级收到

> **调用链说明（v2 修订）**：子代理作为工具注册到 Tool Runtime。agent-loop 的工具阶段由 Loop 统一
> `prepare → execution_mode → invoke`；`invoke` 落到 `Agent` 工具内嵌的 executor，executor 内部调
> `Subagent::dispatch()`。`dispatch()` 内依次调五层内部 trait（Definition→Dispatch→Execution→Result；
> 续命/恢复走 Recovery），执行层先建子会话再 `run_agent`。同步/后台/继承型三态共用这条链，
> 只在“是否等待 `wait_submission`、是否登记任务、用 `create_session` 还是 `fork_session`”上分叉。

```mermaid
sequenceDiagram
    participant AL as 主代理(agent-loop)
    participant TRT as ToolRuntimeService
    participant SG as SubagentCoordinator（对外 Subagent trait）
    participant DF as DefinitionLayer（内部 定义层）
    participant DP as DispatchLayer（内部 派发层）
    participant EX as ExecutionLayer（内部 执行层）
    participant SS as SessionService
    participant AR as AgentRuntime
    participant TR as Task 插件（`TaskRuntimePort`）
    participant EV as 事件发布(ctx.emit)

    AL->>TRT: prepare(ToolCall{name:"Agent", run_mode=background})
    TRT->>TRT: guard/审批 + 参数校验
    TRT->>SG: invoke → 工具 executor → Subagent::dispatch()

    rect rgb(240, 248, 255)
        Note over SG: Subagent::dispatch() 内部依次调用五层 trait
        SG->>DF: resolve_definition(agent_type, active_agents)
        DF-->>SG: AgentDefinition(model, tools, permissionMode, ...)
        SG->>DP: route_and_gate(input, definition, parent_session_id)
        DP->>DP: 路由优先级+门控检查（嵌套深度5/会话并发10）
        DP->>DP: MCP 依赖检查 / 系统提示装配 / 工具池组装
        DP-->>SG: DispatchPlan(形态/模型/工具能力/权限/隔离)
        SG->>SG: 派生 agent_id（UUID）
        SG->>SS: create_session({session_id=agent_id, parent_session_id, ...})
        SS-->>SG: SessionHandle
        SG->>EX: execute(plan, session=子会话) 后台形态
        EX->>TR: register(TaskRegistration{agent_id, child_session_id}) → TaskHandle
        TR->>TR: 分配编号+创建输出文件+状态置运行中
        TR->>EB: publish task.started
        EX->>AR: run_agent(RunAgentRequest{session_id=子会话, prompt, agent_options})
        AR-->>EX: RunAgentReceipt{submission_id, disposition}
        EX-->>SG: BackgroundResult（agent_id + task_id + output_path）
        SG->>SG: 并发计数登记（终态时递减）
    end

    SG-->>TRT: BackgroundResult
    TRT-->>AL: 工具结果返回（父级立即继续工作）

    Note over AR: Loop 在子会话上驱动模型-工具循环
    loop 执行轮次
        AR->>TRT: prepare/invoke(tool, input)（TrustedCaller=子代理身份）
        TRT-->>AR: 工具结果
        EX->>TR: publish_progress
        TR->>EB: publish task.progress
    end

    alt 正常完成 / 异常结束
        AR-->>SG: SubmissionReport（Executed(RunReport)）
        SG->>TR: 状态置终态 → publish task.notification（status=completed/failed）
        TR->>EB: publish task.notification（摘要+输出位置）
        EB-->>AL: 父级下一轮收到通知
    else 用户终止
        AL->>TRT: prepare/invoke(interrupt 工具)
        TRT->>SG: terminate(agent_id)
        SG->>AR: abort(子会话)
        SG->>TR: terminate_task(task_id, is_user_initiated=true) → task.notification（cancelled=true）
    end
    SG->>SG: 递减并发计数；子会话按策略保留（供恢复）或 close
```

**关键点描述**：

1. **调用链：agent-loop → Tool Runtime → `Agent` 工具执行体 → `Subagent::dispatch` → 五层 trait**：
   agent-loop 的工具阶段由 Loop 执行 `prepare → execution_mode → invoke`；`invoke` 落到 `Agent` 工具
   定义自带的执行体（`ToolDefinition.executor`），执行体内部调 `Subagent::dispatch()`。子代理不实现管线，也不实现工具自检。
2. **对外接口与内部五层的调用顺序**（`Subagent::dispatch()` 内部）：
   - **DefinitionLayer**：`resolve_definition` 调 `SubagentCatalogService.get(agent_type)` 取定义（§2.7）；
   - **DispatchLayer**：`route_and_gate` 做路由/门控/MCP 依赖/系统提示装配/工具池组装，返回 DispatchPlan；
   - **ExecutionLayer**：`execute` 按形态执行——先 `create_session`/`fork_session` 得到子会话，
     再 `run_agent`；后台/继承型登记任务，同步不登记；
   - **ResultLayer**：`notify_terminal` 登记终态、去重通知、控制通知预算。
3. **子会话是执行前提**：`AgentRuntimeService` 以 `session_id` 为调度键，因此必须先有子会话；
   普通子代理 `session_id = agent_id`，继承型 fork 用 `fork_session` 返回的会话 ID 作为 agent_id。
4. **派发即返回**：后台形态 `run_agent` 受理后立即返回 `RunAgentReceipt`（`Started`/`Queued`），
   父级不阻塞；子代理异步执行。
5. **事件驱动通知**：task.started → task.progress → task.notification（终态，携带摘要+输出位置）；
   事件经 `ctx.emit` 发布、由 bootstrap `EventMapping` 映射为 SSE，fire-and-forget，不阻塞子代理执行。
6. **权限逐次判定**：子代理每轮工具调用经 Tool Runtime 的 guard/审批链；后台子代理无弹窗走自动决策，
   无决定则拒绝；拒绝只影响当前调用，不终止整个任务。
7. **终态收敛**：`RunReport.outcome`（`Completed/Stopped/Interrupted/Failed`）映射到通知的
   `completed/failed/stopped`；用户终止额外带 `cancelled=true`。
8. **父级下一轮收到通知**：task.notification 进入父级下一轮，父级先看状态与摘要，再决定是否读取完整输出。

### 5.2 核心时序图——同步子代理派发→执行→结果返回父级

> **同步子代理特点**（对比后台）：跟随父工具调用阻塞等待，**不登记任务**（不独立生命周期），
> 无 task.started/task.notification，结果直接作为工具结果返回。实现为
> `create_session → run_agent → wait_submission`；工具调用经 Tool Runtime 的 `prepare/invoke`。

```mermaid
sequenceDiagram
    participant AL as 主代理(agent-loop)
    participant TRT as ToolRuntimeService
    participant SG as SubagentCoordinator（对外 Subagent trait）
    participant DF as DefinitionLayer（内部 定义层）
    participant DP as DispatchLayer（内部 派发层）
    participant EX as ExecutionLayer（内部 执行层）
    participant SS as SessionService
    participant AR as AgentRuntime

    AL->>TRT: prepare(ToolCall{name:"Agent", run_mode=sync})
    TRT->>TRT: guard/审批 + 参数校验
    TRT->>SG: invoke → 工具 executor → Subagent::dispatch()

    rect rgb(240, 248, 255)
        SG->>DF: resolve_definition(agent_type, active_agents)
        DF-->>SG: AgentDefinition(model, tools, permissionMode, ...)
        SG->>DP: route_and_gate(input, definition, parent_session_id)
        DP->>DP: 路由优先级 + 门控检查（嵌套深度5/会话并发10）
        DP->>DP: MCP 依赖检查 / 系统提示装配 / 工具池组装
        DP-->>SG: DispatchPlan(形态=Sync/模型/工具能力/权限/隔离)
        SG->>SG: 派生 agent_id（UUID）
        SG->>SS: create_session({session_id=agent_id, parent_session_id, cwd, agent, permission_mode})
        SS-->>SG: SessionHandle
        Note over SG: 同步形态：不调 TaskRuntimePort::register，不创建输出文件
    end

    SG->>AR: run_agent(RunAgentRequest{session_id=agent_id, prompt, agent_options})
    AR-->>SG: RunAgentReceipt{submission_id, disposition=Started{run_id}}
    Note over SG,AR: 父工具调用阻塞等待
    SG->>AR: wait_submission(session_id, submission_id)
    AR-->>SG: SubmissionReport → RunReport（reply/usage/turn_count/outcome）

    loop 执行轮次（由 Loop 驱动，不在子代理内）
        AR->>TRT: prepare/invoke(tool, input)（TrustedCaller=子代理身份）
        TRT-->>AR: 工具结果
    end

    SG-->>TRT: RunReport
    TRT-->>AL: 工具结果返回（父回合继续，结果直接可用）
```

**同步形态关键点**：

1. **不登记任务**：同步子代理跟随父回合，不调 `TaskRuntimePort::register`，不创建输出文件，不独立生命周期。
2. **先建子会话**：`create_session(session_id=agent_id, parent_session_id)`；再 `run_agent`，
   最后 `wait_submission` 取 `SubmissionReport → RunReport`。
3. **父回合阻塞**：父工具调用等待 `RunReport`，结果直接可用（下一步依赖结果的场景）。
4. **超时提示转后台**：提示由 UI 层实现（界面支持才提示，不强制切换）；后台被整体禁用时一律同步。
5. **调用链与后台一致**：同样经 Tool Runtime 的 `prepare/invoke`，内部同样调五层 trait，
   区别只在 ExecutionLayer 的形态分支（`wait_submission` vs 立即返回）。

### 5.3 核心时序图——继承型 fork 子代理派发→执行→通知→子会话与可选隔离处理

> **继承型 fork 特点**（对比后台）：用 `fork_session` 从父 agent 的会话复制消息链得到子会话，
> **强制后台**（轮次上限见 §11.2.8 备注）、仅交互式会话可用、不能再继承；不走侧链文件，也不再
> “复制父消息+系统提示”由子代理自己实现。调用链与后台一致，区别在 ExecutionLayer 的
> `execute_inherited` 形态 + `SessionForkService`。

```mermaid
sequenceDiagram
    participant AL as 主代理(agent-loop)
    participant TRT as ToolRuntimeService
    participant SG as SubagentCoordinator（对外 Subagent trait）
    participant DF as DefinitionLayer（内部 定义层）
    participant DP as DispatchLayer（内部 派发层）
    participant EX as ExecutionLayer（内部 执行层）
    participant SS as SessionForkService
    participant TR as Task 插件（`TaskRuntimePort`）
    participant EV as 事件发布(ctx.emit)
    participant AR as AgentRuntime

    AL->>TRT: prepare(ToolCall{name:"Agent", inherit=true})
    TRT->>TRT: guard/审批 + 参数校验
    TRT->>SG: invoke → 工具 executor → Subagent::dispatch()

    rect rgb(240, 248, 255)
        SG->>DF: resolve_definition(agent_type, active_agents)
        DF-->>SG: AgentDefinition（继承型：复制父消息+父系统提示）
        SG->>DP: route_and_gate(input, definition, parent_session_id)
        DP->>DP: 前置检查：非交互式拒绝 / 继承型内部再继承拒绝
        DP->>DP: 路由优先级+门控检查(嵌套深度5/会话并发10)
        DP-->>SG: DispatchPlan(形态=InheritFork/继承父模型/强制后台)
        SG->>EX: execute(plan, parent_session_id) 继承型形态
        EX->>SS: fork_session(父 agent_id, None, None, None)
        alt fork 成功
            SS-->>EX: 子会话 ID（= fork 子代理 agent_id）
        else 源会话/转录不可用
            SS-->>EX: ForkError（SessionNotFound/InvalidInput/Persistence）
            EX->>SG: 失败结果（说明原因）
        end
        EX->>TR: register(TaskRegistration{agent_id=子会话ID}) → TaskHandle
        TR->>EB: publish task.started
        EX->>AR: run_agent(RunAgentRequest{session_id=子会话, agent_options{agent_id=子会话, parent_agent_id=父}})
        AR-->>EX: RunAgentReceipt（不等待）
        EX-->>SG: InheritedResult（agent_id + task_id）
        SG->>SG: 并发计数 登记
    end

    SG-->>TRT: InheritedResult
    TRT-->>AL: 工具结果返回（父级立即继续工作）

    Note over AR: 强制后台；Loop 在子会话上驱动模型-工具循环（轮次上限见 §11.2.8 备注）
    loop 执行轮次
        AR->>TRT: prepare/invoke(tool, input)（TrustedCaller=子代理身份）
        TRT-->>AR: 工具结果
        EX->>TR: publish_progress
        TR->>EB: publish task.progress
    end

    AR-->>SG: 终态（SubmissionReport/RunReport）
    SG->>TR: 状态置终态 → publish task.notification
    TR->>EB: publish task.notification（结果 + 子会话/工作区信息）
    EB-->>AL: 父级下一轮收到通知
    SG->>SS: （收尾）子会话保留，按策略 close/delete
    Note over AL: 父级决定是否合并隔离区变更
```

**继承型 fork 关键点**：

1. **继承父上下文**：`fork_session(父 agent_id, at_anchor=None, full=None)` 复制父会话可达消息并重写身份，
   子代理起点即 fork 出的消息链；不加载代理说明文件和版本库状态。
2. **前置检查**（DispatchLayer.route_and_gate）：非交互式会话拒绝、继承型子代理内部再继承拒绝。
3. **强制后台**：继承型一律后台；轮次上限属于 Loop 预算，随 `RunAgentRequest.limits.max_turns`
   交给 Runtime 的 Loop 执行（同步、后台、继承型与静默 fork 同一口径）。
4. **隔离可选（默认不隔离）**：fork 本身不改工作区，子代理沿用父会话的工作目录；只有派发参数
   显式要求隔离时才经会话工作区能力创建临时工作区，失败则任务失败、不回退主工作区。
5. **标识来源**：fork 返回的新会话 ID 就是 fork 子代理的 `agent_id`（不再另行生成）；
   `AgentOptions.agent_id = 新会话 ID`、`parent_agent_id = 父 agent id`。
6. **调用链差异**：与后台一致（`create_session` 换成 `fork_session`），其余仍为 `run_agent` + 任务登记 +
   通知；工具调用经 Tool Runtime 的 `prepare/invoke`。

### 6. 核心时序图——续命：运行中收消息继续 vs 停止后恢复

> **路由优先级**：运行中 > 已停止 > 有记录（仅靠子会话转录恢复）。三者都对应同一个子会话
> `session_id = agentId`，区别只在是否已有活动 Run、实例是否已被 dispose。
> **恢复范围：只处理异步子代理**；同步子代理跟随父回合、fork 子代理随父会话，二者都不做恢复
> （teammate 成员的恢复路由属团队文档）。
>
> **实现状态（2026-12-14）**：`Subagent::send_message` 已落地，路由与本节一致——`Running` 走
> `run_agent(steer = Some(true))` 排队到下一轮，`Completed`/`Failed`/`Terminated` 走恢复层的
> `deliver`（开新一轮、受理即返回，不等待终态），`Pending` 固定拒绝。续命 `resume_stopped`
> 同样放行 `Completed`（“继续一个跑完的子代理”与“重试一次失败的运行”是同一个动作），差别只
> 在它要等到这一轮收场。模型侧的入口是 `SendMessage` 省略 `team_name` 时的子代理分支。


```mermaid
sequenceDiagram
    participant AL as 主代理
    participant SG as SubagentCoordinator
    participant RT as 路由层
    participant SS as SessionService
    participant AR as AgentRuntime

    Note over AL,SG: 场景1：运行中续命（路由命中 运行中）
    AL->>SG: send_message(agent_id, message)
    SG->>RT: 路由收件人（运行中 > 已停止 > 有记录）
    RT-->>SG: 目标仍在运行
    SG->>AR: run_agent(同一子会话, 相同 AgentOptions)
    AR-->>SG: Queued{position}（活动 Run 结束后执行）
    SG-->>AL: 已入队 不新建任务

    Note over AL,SG: 场景2：停止后恢复（路由命中 已停止，子会话仍存在）
    AL->>SG: send_message(agent_id, message)
    SG->>RT: 路由收件人
    RT-->>SG: 目标已停止 但有子会话
    SG->>SS: open_session(agent_id)
    alt 子会话存在且台账里记录是可恢复的终态
        SS-->>SG: SessionHandle
        SG->>AR: run_agent(子会话, 复用 AgentOptions 快照)
        AR-->>SG: RunAgentReceipt
        SG-->>AL: 恢复成功 走正常通知路径
    else 校验失败
        SG-->>AL: 拒绝恢复 说明原因（SessionRecordMissing / Internal）
    end

    Note over AL,SG: 场景3：实例已驱逐 → 直接重建运行
    AL->>SG: send_message(agent_id, message)
    SG->>RT: 路由收件人
    RT-->>SG: 实例已 dispose 但子会话与转录仍在
    SG->>SS: open_session(agent_id) 校验转录可读
    alt 可重建
        SS-->>SG: SessionHandle
        SG->>AR: run_agent(子会话, 复用 AgentOptions 快照)
        AR-->>SG: RunAgentReceipt（Runtime 重建实例）
        SG-->>AL: 恢复成功
    else 不可重建
        SG-->>AL: 拒绝恢复 说明原因（转录缺失 / SessionRecordMissing / Internal）
    end
```

#### 6.1 恢复重建子时序图（场景2/3 共用的上下文重建过程）

> **架构级决策点（v2 修订）**：只恢复**异步子代理**；恢复以“子会话”为唯一上下文来源，
> `open_session(agentId)` 校验子会话后读取转录重建。上下文过滤（未完成工具调用/孤立思考/空白）由
> agent_runtime 的上下文装配负责，子代理只做“已放弃/已过期/任务归属”的业务校验；恢复的执行形态是
> `run_agent`（需要同步结果时再加 `wait_submission`），不再有 `register_foreground`，任务登记统一走 `TaskRuntimePort::register`
> 两套恢复注册。


```mermaid
sequenceDiagram
    participant SG as SubagentCoordinator
    participant SS as SessionService
    participant ST as TranscriptService
    participant AR as AgentRuntime
    participant MD as 父会话通知记录

    Note over SG: 恢复入口：按 agentId 定位子会话与任务
    SG->>MD: 读取失败通知（agentType / errorType / 终态时间）
    alt 异步子代理（子会话存在）
        SG->>SS: open_session(agentId)
        SS-->>SG: SessionHandle（parent_session_id 校验）
        SG->>ST: 读取子会话消息视图 / 转录
        ST-->>SG: 历史消息序列
        SG->>SG: 业务级校验：未完成工具调用/空白由装配层处理；校验已放弃/已过期
    else 子会话已删除/转录缺失
        SG-->>SG: 拒绝恢复（SessionRecordMissing）
    end


    SG->>SG: 追加续接提示（createUserMessage(续接 prompt)）

    alt 同步恢复（后台不可用）
        SG->>AR: run_agent(RunAgentRequest{session_id=子会话, prompt, agent_options})
        SG->>AR: wait_submission(session_id, submission_id)
        AR-->>SG: SubmissionReport → RunReport（供工具结果返回）
    else 异步恢复
        SG->>AR: run_agent(同上)
        AR-->>SG: RunAgentReceipt（不等待）
        Note over SG: 终态通知后置（任务运行时，TODO）
    end
```

#### 6.2 恢复重建关键点

1. **单源为主**：只恢复异步子代理；上下文以子会话转录 + 父会话失败通知为准，不再有 sidecar 双源。

2. **过滤由上下文装配承担**：未完成工具调用、孤立思考、空白内容由 agent_runtime 的上下文装配
   （`remove_incomplete_tools` 等）处理；子代理只在“续接提示”前做业务级校验（任务是否已放弃/过期）。
3. **worktree 可选**：只有派发时要求隔离才涉及会话工作区；不存在“fork 强制临时工作区”的要求，
   也不依赖 mtime 刷新。隔离已落地（见 §2.6）：副本按需建立，收场后按有无未提交变更保留或
   删除；恢复续跑沿用同一副本（路径随会话状态恢复）。
4. **定义还原**：按通知记录里的 `agentType` 还原定义；定义缺失或已变更时降级通用代理，并保持
   `parent_agent_id`/`agent_name` 不变，避免复用比较失败（`AgentOptionsConflict`）。

5. **同步/异步返回形态**：后台被禁用时同步恢复（`run_agent` + `wait_submission`，结果回 `RunReport`）；
   异步恢复 `run_agent` 后立即返回，终态走通知路径。
6. **路由与场景对应（仅异步子代理）**：场景1 命中“运行中”（Runtime 队列受理，不再新建）；
   场景2 命中“已停止”（`open_session` 子会话后 `run_agent`）；场景3 命中“有记录”（实例已 dispose，
   直接 `run_agent`，Runtime 重建实例）。同步子代理与 fork 子代理不参与恢复；teammate 成员的恢复路由属
   团队文档，不在子代理 §6。


### 7. 异常场景设计

| 异常类别 | 异常描述 | 异常处理机制 |
|---|---|---|
| 系统错误 | 代理定义文件读取失败（权限不足/文件损坏） | 跳过该候选继续尝试下一来源，不直接报错；所有来源均不可用则降级通用代理 |
| 系统错误 | 临时工作区创建失败（磁盘满/路径无效） | 继承型子代理任务失败并说明原因，不回退主工作区；Rust 侧返回 `AgentCoordinationError::Internal`（无专用变体）。请求隔离时能力检查先于建会话/分叉，创建失败发生在会话已存在之后，因此会留下一个孤儿子会话（分叉不可回滚） |
| 系统错误 | Rust 侧 panic（unwrap None / 数组越界） | worker 边界收敛为 `AgentError::WorkerFaulted` / `InstanceFaulted`，子代理按失败终态处理；不使用 `catch_unwind` |
| 系统错误 | 事件发布失败（`ctx.emit` / SSE 映射） | 日志记录错误后继续，不阻塞主流程（fire-and-forget） |
| 系统错误 | 会话记录读写失败（恢复时） | 拒绝恢复并说明原因（会话记录缺失） |
| 系统错误 | LlmProvider 调用失败（限流/服务端错误） | 作为可恢复候选，任务标记失败，等待用户恢复 |
| 用户输入错误 | 创建子代理时任务描述/说明缺失 | 校验拒绝，返回 `AgentCoordinationError::MissingField`，SDK 返回 400，一次列出缺失项 |
| 用户输入错误 | 指定的代理类型不存在 | 拒绝创建并列出可用类型，返回 `AgentCoordinationError::AgentTypeNotFound` |
| 用户输入错误 | 收件人格式非法（既不是团队名册名也不是子代理标识） | 拒绝，团队路径要求名册成员名，子代理路径要求标识 |
| 用户输入错误 | 恢复时选择不在候选中的编号 | 拒绝并回显 |
| 业务逻辑错误 | 嵌套深度超限（>5 层） | 拒绝启动，返回当前深度与上限，不创建任务 |
| 业务逻辑错误 | 会话并发超限（>10） | 拒绝启动，返回当前运行数与上限，提示等待已有子代理完成或调高上限 |
| 业务逻辑错误 | 继承型在非交互式会话使用 | 拒绝，继承型仅交互式会话可用 |
| 业务逻辑错误 | 继承型子代理内部再次继承 | 拒绝，避免无限套娃 |
| 业务逻辑错误 | 恢复候选不满足"同任务后续无成功通知" | 跳过该候选而非报错 |
| 业务逻辑错误 | 后台被整体禁用（`CODEAGENT3_DISABLE_BACKGROUND_TASKS`） | 后台不可用，一律同步；不提示转后台，不执行自动后台 |
| 业务逻辑错误 | 重复终态通知 | 同一任务只接受第一个终态，重复完成/失败不重复通知 |
| 安全类异常 | 后台子代理无界面请求权限询问 | 不可弹窗；走自动决策钩子，无决定则拒绝，不得默认放行 | **恢复**：拒绝后任务标记"权限被拒"，父级收到拒绝原因可重试或终止；无自动放行路径 |
| 安全类异常 | 子代理输出文件跟随任意快捷方式 | 读取入口限定在会话输出目录，不跟随无关快捷方式 | **终止**：发现跟随快捷方式时拒绝本次读取（返回读取失败），记 WARN 日志；不终止任务，仅跳过本次读取 |
| 安全类异常 | 完成通知内容伪造 | 通知内容必须做转义，防止子代理输出伪造通知结构 | **恢复**：转义失败→丢弃本次通知 + 记 ERROR 日志 + 任务标记可疑（终态通知标记"内容转义失败"），父级可查询任务状态感知 |
| 安全类异常 | 终止操作跨会话/跨父级误杀 | 终止必须校验任务归属 | **终止**：校验失败时拒绝终止操作（返回 `AgentCoordinationError::NotOwner`），任务不受影响继续运行 |
| 安全类异常 | 隔离区清理删除有未提交变更的目录 | 有变更时保留并返回路径，不删除 | **恢复**：保留工作区并返回路径与分支信息，提示父级合并；无变更则清理 |
| 系统负载 | 多 session 并发子代理派发堆积 | 会话并发上限 10 + 嵌套深度 5，门控检查在派发前完成 |
| 系统负载 | 通知过多淹没父级 | 每轮通知预算 5 条/32000 字符，超出推迟到下一轮；硬上限 200 条/160000 字符 |
| 系统负载 | 大输出拖垮上下文 | 单次通知结果约 8000 字符（上限 32000）；输出读取走子会话转录，由会话/转录服务的读取限额约束；**不单独建输出文件**（C7） |

---

