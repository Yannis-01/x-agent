# Agent协同 · 子代理设计：上游依赖 trait 与跨模块调用

> 本文是 [Agent协同 · 子代理（Subagent）设计](../subagent.md) 的一部分，包含原设计文档的第 3.1.6.4 节的「3. 上游依赖 trait 清单表」与「4. 跨模块调用关系图」。各章内容原样保留，章节编号沿用拆分前的设计文档。

### 3. 上游依赖 trait 清单表

| trait/服务 | 用途 | 子代理如何使用 | 注入方 |
|---|---|---|---|
| `ToolRuntimeService` | 工具注册与执行 | `apply` 注册 `Agent` 工具定义（executor 内嵌）；每次工具调用经 prepare/invoke；guard/审批绑定由权限插件注册 | tool_execution（核心） |
| `SessionService` | 会话创建与查询 | 普通子代理 `create_session(session_id=agent_id, parent_session_id)`；恢复 `open_session`；收尾 `close_session/delete_session` | session_management |
| `SessionForkService` | 会话分叉 | 继承型 fork `fork_session(父 agent_id)` 得到子会话；`list_children` 列子会话 | session-fork |
| `AgentRuntimeService` | 运行调度 | `run_agent` 提交输入；同步 `wait_submission`；终止 `abort`；收尾 `dispose`；查询 `status/list` | agent_runtime |
| `TaskRuntimePort`（本仓契约 crate，唯一实现 `TaskJobsRuntime`） | 任务登记/通知 | `is_available/register/mark_running/output_ref/progress/finish/stop`；适配器映射到任务注册表（`codeagent.execution.task-jobs`），`is_available` 恒 `true` | Task 插件（`task-jobs`，服务槽在契约仓 `task-jobs-contracts::services`，必需依赖） |
| `SubagentCatalogService` | 代理定义目录 | `get/list` 取定义；按 mode 过滤并映射工具/模型/权限（§2.7） | subagent_management（已实现） |
| 权限与审批（permission + authorization_and_approval） | 权限决策 | 子代理不直接调用；工具调用由 Tool Runtime guard/审批链裁决，后台 ask 无应答即拒绝 | 权限模块 |
| `SettingsProvider` | 配置管理 | 代理定义文件路径解析、门控阈值读取 | 配置管理 |
| `TranscriptService` | 转录读取 | 恢复时读取子会话转录；fork 子会话可选校验 | session_management |

### 4. 跨模块调用关系图

```text
┌─────────────────────────────────────────────────────────────────────┐
│  基层消费者：agent-loop（主代理）/ workflow（agent() 原语）            │
└──────────────────────────────┬──────────────────────────────────────┘
                               │ 通过 ToolRuntimeService 发起工具调用
                               ▼
┌─────────────────────────────────────────────────────────────────────┐
│  ToolRuntimeService（codeagent.tool.runtime）                        │
│  prepare(ToolCall) → guard/审批 → invoke(ToolPreparedCall)           │
│  注册：ToolDefinition(name="Agent")（执行体在定义内，无独立执行绑定） │
└──────────────────────────────┬──────────────────────────────────────┘
                               │ 执行体内部调用 Subagent::dispatch()
                               ▼
┌─────────────────────────────────────────────────────────────────────┐
│                  SubagentCoordinator (子代理子模块)                  │
│  ┌────────────┐  ┌────────────┐  ┌────────────┐  ┌────────────┐    │
│  │ definition │  │  dispatch  │  │ execution  │  │   result   │    │
│  └────────────┘  └────────────┘  └─────┬──────┘  └─────┬──────┘    │
│  ┌────────────┐                       │                │            │
│  │  recovery  │                       │                │            │
│  └────────────┘                       ▼                ▼            │
│        上游服务（均经 Cordis ServiceRef 注入）                        │
│  ┌──────────────┐ ┌──────────────┐ ┌──────────────────────────────┐ │
│  │ SessionService│ │SessionFork   │ │ AgentRuntimeService          │ │
│  │ create/open/  │ │ fork_session │ │ run_agent/wait_submission/   │ │
│  │ close/delete  │ │ list_children│ │ abort/dispose/status/list    │ │
│  └──────────────┘ └──────────────┘ └──────────────────────────────┘ │
│  ┌──────────────┐ ┌──────────────┐ ┌──────────────────────────────┐ │
│  │ ToolRuntime  │ │ TaskRuntime  │ │ TranscriptService            │ │
│  │ prepare/invoke│ │ （预留）     │ │ 读取子会话转录（恢复）       │ │
│  └──────────────┘ └──────────────┘ └──────────────────────────────┘ │
└─────────────────────────────────────────────────────────────────────┘
```

**调用链说明**：子代理作为工具（`Agent`）注册到 Tool Runtime。

- **注册**：`apply` 时 `register(scope, ToolDefinition, options)` 并让工具定义自带执行体；
  defer 时先 `unregister(&ToolRegistration)` 再 `drain_registration(&ToolRegistration)`，排空该注册名下的在途调用
  （`drain_execution` 只用于 around/delegate 绑定，本插件不使用）。
- **调用**：agent-loop 的工具阶段由 Loop 统一执行 `prepare → execution_mode → invoke`；`invoke` 落到
  `Agent` 工具内嵌的 executor，executor 内部调 `Subagent::dispatch(input, caller)`。
- **执行**：`dispatch()` 内依次调用五层内部 trait（Definition→Dispatch→Execution→Result；续命/恢复走 Recovery）；
  执行层先 `create_session`/`fork_session` 得到子会话，再 `run_agent` 委托 agent_runtime 驱动模型-工具循环。
- **元数据**：子会话建好之后、`run_agent` 之前，执行层经 `SubagentMetadataStore` 把这次派发的元数据写到父会话的
  `subagents/agent-<id>.meta.json`（fs 服务 + 会话服务；目录由 `SessionApi::get_session_data_dir` 回答，见 §3.1.6.12）。
  结果层在首次写入台账终态时读回同一份文件、补 `status`/`endTime`；同一份存储同时经
  `SubagentMetadataService` 发布，供 `session.children` 等只读消费方使用。
- **同步/后台**：同步形态 `wait_submission` 等待终态；后台形态立即返回（任务经 `TaskRuntimePort::register` 真实登记），终态由任务侧结算。
- **查询类**：`get_subagent_result/wait_subagents/list_subagents` 不再经工具管线，由 agent-loop 或其他插件经
  `Subagent` trait 直接调用（结果来自进程内台账 + Runtime 报告 + 子会话转录）。

**依赖方向约束**：

- 子代理 → ToolRuntimeService（工具注册/执行）、SessionService/SessionForkService（子会话）、
  AgentRuntimeService（运行）、TaskRuntimePort（映射到任务注册表，必需依赖）；
  这些服务不反向依赖子代理。
- 子代理不反向依赖 agent/server/tui；Agent Team 与 Workflow 复用子代理作为执行底座（通过 `Subagent` trait 调用）。

**权限决策机制**：分两层——①父级调用 Agent 工具这一次的权限：由 Tool Runtime 的 guard + 审批插件裁决
（`authorization_and_approval` 注册的 guard/ask 绑定，子代理自身不声明权限规则）；②子代理运行中每次工具调用：
Loop 用 `(agent_context.agent_id, LoopInput.session_id)` 铸造 `TrustedCaller`，白/黑名单来自
`AgentOptions.tool_policy`，同样走 guard/审批链。subagent 特有门控（嵌套深度/会话并发/模型选择）不在 Tool Runtime，
在 `Subagent::dispatch()` 内部闭环。详见 §3.1.6.11 §2.1。

---

