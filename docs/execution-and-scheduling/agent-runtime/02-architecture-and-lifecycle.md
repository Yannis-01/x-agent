# AgentRuntime 设计：插件结构、标识与生命周期

> 本文是 [AgentRuntime 详细设计 V1.3](../agent-runtime-design.md) 的一部分，包含原设计文档的第 2、3 章。各章内容原样保留，章节编号沿用拆分前的设计文档。

## 2. 插件与模块结构

```mermaid
flowchart TD
    H["Host · 调用方"] -->|"runAgent(sessionId, prompt, agentOptions)"| RT["AgentRuntime · 运行入口"]
    subgraph PLG["Agent 插件"]
        subgraph RM["AgentRuntime 模块"]
            RT --> REG["AgentRegistry · map SessionId → AgentInstance"]
            RT --> FAC["AgentFactory"]
            REG --> INST["AgentInstance"]
            FAC -->|"构造实例 + AgentContext"| INST
            INST -->|"持有"| CTX["AgentContext"]
            INST --> IBX["PendingInputs + RunWorker"]
        end
        subgraph LM["Loop 模块"]
            LF["LoopFactory · create(LoopInput)"]
            LH["LoopHandle · run / abort / status"]
            ENG["LoopEngine · 单 Run 执行"]
            LCTX["LoopContext · Run 私有"]
            LF --> LH
            LH --> ENG
            ENG --> LCTX
        end
        IBX -->|"create(LoopInput) → run()"| LF
        LH -->|"LoopReport"| IBX
    end
    RT -->|"② querySession → resumeSession / createSession"| SP["会话插件 · 内存 Session"]
    ENG -->|"Context Assembly 按 sessionId"| SP
```

| 模块 | 具体职责 | 不负责 |
|---|---|---|
| AgentRuntimeController | 插件代次内的单例 Cordis 服务：持有 `ctx` 与 `AgentRuntimeService`，实现 `AgentRuntimeApi`，登记代次清理 | 调度状态、Loop 内部执行、会话持久化 |
| AgentRuntimeService | Runtime 的内部调度实现：实例注册表、限额、Loop 装配、会话准备、对话历史；不实现对外契约 | Cordis 生命周期、对外接口命名 |
| AgentRuntimeApi | `core-services` 中的业务接口契约，由 Controller 实现 | 数据结构定义、实例句柄 |
| AgentRegistry | 实例注册表与进行中的共享创建；按代际摘除 | 运行调度、任务跟踪 |
| （AgentFactory） | V1.3 的独立工厂；V2 已内联为 `normalize_request` + `AgentInstance::new`（见 §16.3） | 会话查询/准备、排队 |
| AgentInstance | 上下文所有权、PendingInputs、常驻 RunWorker、ActiveRun、完成记录 | 模型请求、工具执行 |
| AgentContext | 实例身份、工具名单、模型快照与服务访问 | 单次输入、LoopContext、会话历史、并发上限 |
| SessionDelegate | `querySession` / `resumeSession` / `createSession`，把落盘会话加载到自身内存并返回 `Option<SessionData>` | 运行调度、会话内容 |
| LoopFactory / LoopHandle | 为一次 Run 准备 Loop、执行并返回 `LoopReport`、维护 `LoopStatus` | 实例注册、队列、Followup |

依赖方向是单向的：`runtime` 依赖 `loop_runtime` 的公开入口（`LoopFactory` / `LoopHandle` / `LoopReport`），`loop_runtime` 不依赖 `runtime`。两者同属一个插件 crate，插件激活时装配为一个整体；外部只看到 `AgentRuntimeController` 暴露的业务入口，不区分两个模块。会话插件与 Loop 的阶段 Handler 由组合根在激活时注入，Runtime 不感知其内部实现。

### 2.1 Cordis 服务化装配（V2 实现）

V2 把"插件代次资源"与"业务接口"拆成两层，避免 Runtime 既是生命周期所有者又暴露全部方法：

| 对象 | 生命周期 | 持有内容 | 暴露方式 |
|---|---|---|---|
| `AgentRuntimeController` | 一次 Cordis 插件代次 | `ctx: PluginRunContext` + `Arc<AgentRuntimeService<F,S>>` | 通过 `ctx.provide` 注册为 Cordis 服务（`Service::NAME = agent_runtime`），实现 `AgentRuntimeApi` |
| `AgentRuntimeService` | 随 Controller 代次 | `ctx`、运行时标识、限额、Loop 装配、会话准备、对话历史、实例注册表 | 仅被 Controller 调用；也可独立构造用于测试或自定义装配 |
| `AgentInstance` | 每个 `sessionId` 一例 | `ctx`、实例上下文、状态锁、活动 Run、两条输入队列（排队 / 插队）、唯一 worker | `AgentHandle` / `AgentSnapshot` |

- **接口契约位置**：`AgentRuntimeApi` 声明在 `core-services/src/execution-and-scheduling/runtime.rs`，只引用 `core-contracts` 的数据结构。实例控制句柄 `AgentHandle` 是插件自身的具体类型，不进入契约；`get` 作为 Controller 的固有方法暴露。
- **分层**：`AgentRuntimePlugin`（Cordis 入口）→ `AgentRuntimeController`（实现契约，只转发）→ `AgentRuntimeService`（内部调度函数，不实现契约）→ `AgentInstance`（单会话执行）。
- **装配顺序**：`AgentRuntimeController::new(ctx)` 解析可选模型服务并构造唯一的 `AgentRuntimeService`，再经 `with_service` 登记代次清理（`shutdown(AbortActive)`）。插件入口 `apply(&self, ctx)` 只做"实例化 Controller + `ctx.provide`"，不再接收模型或配置入参。
- **上下文传递**：`PluginRunContext` 沿 Controller → Service → Instance → Worker 向下游传递；契约 `AgentContext` 保持纯数据不变。
- **模型依赖**：宿主通过 `LlmRuntimePlugin` 发布 `LlmRuntimeService`。Loop 在模型请求阶段通过 `plugin_ctx` 查找服务并调用 `LlmRuntimeApi`。服务缺席时跳过请求。
- **实例注册表**：`SessionId → Arc<AgentInstance>` 的映射与进行中的共享创建（`creating`）由 `AgentRuntimeController` 持有；每次 `promptAsync`/`runAgent` 按 `sessionId` 创建或复用 `AgentInstance`，实例数量由 `RuntimeConfig.max_instances` 约束。

## 3. 标识与生命周期

| 标识 | 用途 | 分配者 |
|---|---|---|
| RuntimeId | 标识 Runtime 实例 | 插件激活时 |
| SessionId | 外部路由键，关联会话 | 调用方 |
| AgentInstanceId | 区分同一 Session 的新旧代际（仅先后存在，不并存） | Runtime 分配的 Runtime 内唯一字符串 |
| RunId | 单次运行隔离；每条输入各一个 | Runtime：空闲输入在接纳时预留，排队输入在出队时分配 |
| SubmissionId | 每条已受理输入，用于等待与追踪 | Runtime 分配的实例内唯一字符串 |

所有标识在 `core-contracts` 中都是 `String` 的不透明 newtype（`id_type!` 宏生成），只承诺 Runtime 内唯一，**不是单调递增整数**。V2 用承载序号的字符串实现唯一性：Runtime 为 `runtime-<n>`，实例为 `<runtime_id>-i<n>`，提交为 `<instance_id>-s<n>`，Run 为 `<instance_id>-r<n>`；调用方不解析这些格式。

Session 数据由会话插件持有，可以比 AgentInstance 存活更久。实例 Dispose 不等于删除会话；之后再次 `runAgent` 同一 Session，会创建新实例并重新走一次"查询 → 恢复或创建"（会话插件此时通常只是复用内存对象）。`RunId` 在 Runtime 与 Loop 模块之间是同一个标识，不重复定义两个运行 ID；Loop 在自己的运行资格上绑定该 RunId。`ExecutionId` 不作为核心结构，需要批次追踪时放进扩展元数据。

同一 `SessionId` 的实例是**先后替换**关系，任何时刻至多一个活体实例，新旧代际不并存：新实例只在前一实例移出映射之后才能创建。`AgentInstanceId` 正是用来区分这种先后代际，而不是表示多个实例同时存在。

```mermaid
stateDiagram-v2
    state Active {
        [*] --> Idle
        Idle --> Running: 接纳输入 / RunWorker 启动
        Running --> Running: Run 安全退出且队列非空
        Running --> Idle: Run 安全退出且队列为空
    }
    Active --> Closing: dispose / shutdown
    Closing --> Closed: Run 已退出、worker 已 join、映射已移除
    Closed --> [*]
    note right of Active
        abort 只是事实（abort_requested），不单独成态；
        run() panic / 报告不可信 → 实例置 fault，
        对外状态回到 Idle，新输入返回 InstanceFaulted
    end note
```

| 对象 | 创建 | 释放 | 是否跨 Run |
|---|---|---|---|
| Global services（会话插件、模型、工具） | 宿主启动 | 其所有者关闭 | 是 |
| AgentInstance / AgentContext | 实例创建者（V2 为 `AgentInstance::new`） | 实例 `Closed` | 是 |
| ActiveRun / RunInput | 每次接纳输入 | Run 结算完成 | 否 |
| LoopHandle（`ActiveRun.loop_handle`） | `begin_run` 时 `create` | Run 结算完成 | 否 |
| LoopContext | Loop 模块内部，每次 Run 一份 | Run 结束 | 否 |
