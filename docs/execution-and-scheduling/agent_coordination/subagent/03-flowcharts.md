# Agent协同 · 子代理设计：核心流程图

> 本文是 [Agent协同 · 子代理（Subagent）设计](../subagent.md) 的一部分，包含原设计文档的第 3.1.6.3 节的「1. 核心流程图」至「4. 中断后批量恢复流程」。各章内容原样保留，章节编号沿用拆分前的设计文档。

## 3.1.6.3 关键实现逻辑

> **当前实现状态（阅读本节前先看）**：同步子代理路径可用（`create_session → run_agent →
> wait_submission`）；**后台子代理是预留**（任务运行时未实现，当前降级同步）；**继承型 fork 是预留**
> （任务运行时未实现前拒绝启动，且 `fork_session` 本身仍是桩实现）。图 2/5.1/5.3 中的
> `TaskRuntimePort::register`、`task.notification` 步骤按"预留接线、未实现"理解；task.* 事件同样未发射、未映射（§2.3）。
> 深度口径、工具暴露、嵌套只能同步的规则见 §3.1.6.1 实现要点 2/3。


### 1. 核心流程图——子代理派发主流程（路由优先级 + 门控 + 三态分支）

> 本图描述的是 **Subagent::dispatch() 内部**的路由优先级 + 门控 + 三态分支逻辑。
> 入口是 Tool Runtime 的工具调用：agent-loop 的工具阶段执行 `prepare → invoke`，`invoke` 落到
> `Agent` 工具内嵌的 executor，executor 内部调 `Subagent::dispatch()`。执行层先建子会话
> （`create_session` 或 `fork_session`），再 `run_agent`。

```mermaid
flowchart TD
    A[工具阶段 prepare(Agent 工具调用)] --> B{显式继承型?}
    B -- 是 --> C[继承型 fork 路径]
    B -- 否 --> D{具名代理类型?}
    D -- 是 --> E[具名代理路径]
    D -- 否 --> F[通用代理兜底]
    E --> G{派发门控检查}
    F --> G
    C --> G2{继承型前置检查}
    G2 -- 非交互式会话 --> R1[拒绝 继承型仅交互式可用]
    G2 -- 在继承型子代理内部 --> R2[拒绝 不能再继承]
    G2 -- 通过 --> G
    G -- 嵌套深度>5 --> H[拒绝启动 返回当前深度与上限]
    G -- 会话并发>10 --> H2[拒绝启动 返回当前运行数与上限]
    G -- 通过 --> I{执行方式判定}
    I -- 继承型强制后台 --> J[后台执行]
    I -- 定义强制同步 --> K[同步执行]
    I -- 调用方要求后台且后台可用 --> J
    I -- 后台被整体禁用 --> K
    I -- 其他默认 --> J
    J --> L[派生 agent_id UUID]
    K --> L
    L --> M[create_session session_id=agent_id 或 fork_session]
    M --> N[run_agent session_id=子会话]
    N -- 后台 --> O[登记任务并立即返回 父级继续]
    N -- 同步 --> P[wait_submission 阻塞父工具调用]
    O --> Q[Loop 异步执行 每轮 task.progress]
    P --> R[RunReport 作为工具结果返回]
```

### 2. 核心流程图——后台子代理经 `TaskRuntimePort` 登记的全生命周期

```mermaid
flowchart TD
    A["Subagent::dispatch(run_mode=background)"] --> B[解析代理定义 装配模型/提示/工具能力/权限/隔离]
    B --> C[派生 agent_id UUID]
    C --> D[create_session session_id=agent_id parent_session_id=父会话]
    D --> E["TaskRuntimePort::register 登记任务"]
    E --> F["Task 侧分配编号 + 输出引用（output_ref）并置运行中"]
    F --> G[广播 task.started（Task 插件发射，未落地）]
    G --> H[run_agent 提交运行 立即返回回执]
    H --> I[父级继续工作 不阻塞]
    I --> J[Loop 在子会话上异步执行]
    J --> K{执行过程}
    K -- 每轮工具调用 --> L[publish task.progress]
    K -- 模型输出增量 --> L2[message.part.delta]
    L --> M{终态判定}
    L2 --> M
    M -- 正常结束 --> N1[status=completed 广播 task.notification 含摘要+输出位置]
    M -- 异常结束 --> N2[status=failed 广播 task.notification 含失败原因]
    M -- 用户终止 --> N3[abort(子会话)+terminate_task 广播 task.notification cancelled=true]
    M -- 父级回退放弃 --> N4[不投递完成通知 但仍关闭任务状态]
    N1 --> O[父级下一轮收到通知]
    N2 --> O
    N3 --> O
    O --> P{父级是否处理过?}
    P -- 调用过工具/用户发消息 --> Q[status=manual_retry]
    P -- 仅限流/系统唤醒/无后续 --> R[status=recommended_retry]
    P -- 父级从未得知 --> R
    Q --> S[加入恢复候选]
    R --> S
```

### 3. 核心流程图——继承型 fork 子代理流程

```mermaid
flowchart TD
    A[调用方显式选择继承型] --> B{前置检查}
    B -- 非交互式会话 --> R1[拒绝 继承型不可用]
    B -- 在继承型子代理内部 --> R2[拒绝 不能再继承 避免无限套娃]
    B -- 通过 --> C[fork_session 父 agent 的会话]
    C --> D{fork 成功?}
    D -- 否 源会话/转录不可用 --> R3[任务失败 说明原因 不回退主工作区]
    D -- 是 --> E[新会话 ID 即 fork 子代理 agent_id]
    E --> F[登记任务 TaskRuntimePort::register]
    F --> G[run_agent 强制后台 轮次上限见 §11.2.8]
    G --> H[不加载代理说明文件和版本库状态]
    H --> I[Loop 在 fork 子会话上执行 工具经 Tool Runtime]
    I --> J{终态}
    J -- 完成/失败/终止 --> K{派发参数要求隔离?}
    K -- 是 --> L[按会话工作区策略处理 失败不回退]
    K -- 否 --> M[子会话保留 供恢复/审计]
    L --> N[通过通知返回结果与子会话信息]
    M --> N
    N --> O[父级决定后续处理 含是否合并隔离区变更]
```

### 4. 核心流程图——中断后批量恢复流程

```mermaid
flowchart TD
    A[用户/调用方发起恢复查询] --> B[读进程内派发台账 该父会话的记录]
    B --> C{记录状态是 Failed?}
    C -- 否（含 Terminated / Completed / Running） --> F[不列入候选]
    C -- 是 --> D{error_type 属于已知失败类型?}
    D -- 否 --> F
    D -- 是 rate_limit / api_error / no_response_requested --> E[列入候选]
    E --> H{同父会话此后已有成功终态?}
    H -- 是 --> K[status=manual_retry]
    H -- 否 --> L[status=recommended_retry]
    K --> M[候选数组返回 含 agentId/errorType/status/summary]
    L --> M
    M --> N{用户选择 agentIds?}
    N -- 未选择 --> O[空操作]
    N -- 含不在候选的 ID --> P[进入 rejectedAgentIds 其余照常]
    N -- 选择若干 --> Q[逐个 run_agent 续跑（台账里 Terminated 的记录也可续命）]
    P --> Q
    Q --> R[单个失败不影响其余]
    R --> S[返回 attempts + rejectedAgentIds]
```

