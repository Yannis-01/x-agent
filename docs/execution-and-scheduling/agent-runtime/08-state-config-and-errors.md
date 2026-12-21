# AgentRuntime 设计：状态、配置与错误模型

> 本文是 [AgentRuntime 详细设计 V1.3](../agent-runtime-design.md) 的一部分，包含原设计文档的第 9、10 章。各章内容原样保留，章节编号沿用拆分前的设计文档。

## 9. 状态与快照

### 9.1 Agent 状态机

Runtime 内部维护一个状态机（`v2::runtime::state`），`AgentState` 保存在实例里，包含三份状态：

```rust
pub struct AgentState {
    status: VisibilityStatus,     // 对外 idle / busy / requires_action；派生缓存，refresh 时写回
    pub loop_status: LoopStatus,  // 来自 Loop 句柄：idle/running/interrupting
    pub agent_status: AgentStatus, // creating/running/pending/aborting/idle/disposing/disposed
}
```

`status` 不单独迁移：`apply` 在写回 `agent_status` / `loop_status` 时同步算出并写回
`status`；查询时 `refresh(InstanceFacts)` 再按最新的实例事实重算一次（活跃 Run 可能在
两次迁移之间出现）。查询时先按 `loop_handle.status()` 采样 `loop_status`、再刷新派生的
`status`，最后把 `identity` 与 `AgentState` 组装成 `AgentSnapshot` 返回
（`AgentHandle::snapshot_view()`）。

每次动作统一三步：`authorize`（只校验，返回 `Step`）→ `apply`（写回 `agent_status` /
`loop_status` 并同步计算 `status`）→ 发事件。非法路径返回 `TransitionError { status, action }`。
`AgentSnapshot` 只在查询时由 `snapshot_view` 组装：刷新 `status` 后把 `identity` 与
`AgentState` 放进去返回；watch 通道只发布持久化的 `AgentState`，不承载快照。

**Agent 级迁移表**

| 当前 \ 动作 | create | run | ask | reply | abort | dispose |
|---|---|---|---|---|---|---|
| creating | creating | running | — | — | aborting | disposing |
| running | — | — | pending | — | aborting | disposing |
| pending | — | running | — | running | aborting | disposing |
| aborting | — | — | — | — | — | disposing |
| idle | — | running | — | — | — | disposing |
| disposing | — | running（仅 Graceful 排空） | — | — | — | — |
| disposed | — | — | — | — | — | — |

**Loop 级迁移表**

| 当前 | 前置条件 | loop run | loop abort | loop finish |
|---|---|---|---|---|
| running | loop idle | loop running | — | — |
| running | loop running/interrupting | — | loop interrupting | loop idle；agent → idle/running |
| aborting | loop running/interrupting | — | loop interrupting | loop idle；agent → idle/running |
| disposing | loop running/interrupting | — | loop interrupting | loop idle；agent 保持 disposing |

- `loop finish` 的 Agent 目标取决于队列：有排队工作 → `running`（直接衔接下一次执行），否则 → `idle`；`disposing` 保持。
- 创建失败或启动前取消没有可结束的 Loop，走内部 `complete_run`：非 `disposing/disposed` 落到 `idle` / `running`。
- `ask` / `reply` 是权限等待的专属动作：`permission-approval/request.asked` 通知到达时 `running → pending`（对外 `requires_action`）；`permission-approval/request.resolved` 到达后查询该会话剩余的待审批数量，归零才 `pending → running`。计数查询与状态迁移之间可能又出现新的 ask，实例用本地等待序号复核，序号前移就保持等待。计数查询失败时保持 `pending`，由下一次回复重试。
- `dispose` 动作只到 `disposing`；worker 退出后由 `complete_dispose` 完成 `disposing → disposed`。

事件名（变更后发出）：`agent-runtime/agent.created`、`agent-runtime/agent.started`、`agent-runtime/agent.asked`、`agent-runtime/agent.replied`、`agent-runtime/agent.aborting`、`agent-runtime/agent.disposing`、`agent-runtime/agent.disposed`、`agent-runtime/loop.started`、`agent-runtime/loop.aborting`、`agent-runtime/agent.completed`。

**对外状态计算**

```rust
pub fn compute_status(
    agent_status: AgentStatus,
    loop_status: LoopStatus,
    facts: InstanceFacts,
) -> VisibilityStatus {
    match agent_status {
        AgentStatus::Disposed => VisibilityStatus::Idle,
        AgentStatus::Pending => VisibilityStatus::RequiresAction,
        AgentStatus::Creating | Running | Aborting | Disposing => VisibilityStatus::Busy,
        AgentStatus::Idle => {
            if facts.active_run || loop_status != LoopStatus::Idle {
                VisibilityStatus::Busy
            } else {
                VisibilityStatus::Idle
            }
        }
    }
}
```

- `pending` 表示权限请求已发出、该会话的待审批计数尚未归零，归为 **requires_action**。
- `disposed` 恒为 idle，不受残留事实影响；`idle` 但仍有活动 Run 或 Loop 运行 → busy。
- 契约 `AgentSnapshot` 已收敛为 `{ identity, agent_state }`；`AgentState` 同时承载 `status`（idle/busy/requires_action）、`loop_status` 与 `agent_status`（creating/running/pending/aborting/idle/disposing/disposed）。

| 事实 | 权威层 | 写入者 |
|---|---|---|
| `AgentState` | Runtime 状态机 | 各动作的 `apply`（校验通过才写） |
| `InstanceLifecycle` | Runtime | RunWorker / dispose 流程（只做门禁） |
| `followup`、`steer`、`active_run`、`abort_requested` | Runtime | RunWorker / abort 流程 |
| `LoopStatus` | Loop 模块 | `LoopHandle::status()`（V2；V1.3 概念名 `LoopControl`） |
| `loop_status`（契约快照采样） | Loop 模块 | Runtime 在读取契约快照时采样 `LoopHandle::status()`，写回状态机里的 `loop_status`，不合成、不发布。一种情况下采到的值不写回：采到空闲，而这次 Run 仍占用活动槽位、尚未进入续推占位（见下文） |

### 9.2 状态快照与日志

状态以 `watch` 发布最新 `AgentState`（`AgentHandle::subscribe_state()`），允许合并中间变化；订阅者变慢不得阻塞 worker，丢弃中间值、从下一次状态恢复即可。状态机事件通过 Cordis 上下文 `ctx.emit` 同步发布（负载为 [Agent Runtime 事件设计](../agent-runtime-events.md) 第 5 节定义的领域载荷；生命周期事件为身份 + 迁移后的 `AgentState` + `RunId`，外层使用契约仓 `EventEnvelope::now` 生成统一的事件信封），监听方错误不打断状态机。读取 `status()` / `list()` 时采样到的 Loop 状态写回状态机里的 `loop_status`，查询本身不唤醒订阅者。

**一种采样结果不写回。** 真实的 Loop 句柄在交出报告之前就回到空闲。查询恰好在"Loop 已回到空闲"和"这次 Run 结算"之间发生时，采到的是空闲，而这次 Run 仍占用活动槽位、还没有进入续推占位。这时 Runtime 不把采到的空闲写回状态机：结算要靠状态机里"Loop 仍在运行"这个条件，才会经状态机结束这次 Run 的 Loop；提前写回会让结算跳过这一步，回到空闲的对外状态变化因此丢失，续推询问也不再发布。

其余情况照常写回：采到运行中或中断中时写回；活动槽位里没有 Run，或这次 Run 已经进入续推占位时，采到空闲也写回。

这样做的代价是，在上述那个很短的窗口里，查询报告的 Loop 状态是"运行中"或"中断中"，而不是实际上的"空闲"。对外状态在这段时间是忙，不受影响。

### 9.2.1 事件目录与触发

| 事件 | 触发场景 | 负载 |
|---|---|---|
| `agent-runtime/agent.created` | 实例构造完成 | 身份 + `AgentState(Creating)` |
| `agent-runtime/agent.started` | worker 为一次 Run 执行 `run` 迁移 | 身份 + 状态 + `RunId` |
| `agent-runtime/agent.asked` | `permission-approval/request.asked` 到达，实例 `running → pending` | 身份 + 状态 + `RunId` |
| `agent-runtime/agent.replied` | 会话待审批计数归零，实例 `pending → running` | 同上 |
| `agent-runtime/agent.aborting` | `request_abort` 受理成功 | 同上 |
| `agent-runtime/agent.disposing` | `begin_shutdown` 的 `dispose` 迁移 | 同上 |
| `agent-runtime/agent.disposed` | `complete_dispose` 收尾 | 同上 |
| `agent-runtime/loop.started` | `loop run` 迁移 | 同上 |
| `agent-runtime/loop.aborting` | `loop abort` 迁移 | 同上 |
| `agent-runtime/agent.status_changed` | 派生 `status` 真的变化 | 身份 + `status`（idle/running/requires_action） |
| `agent-runtime/agent.completed` | 每个 Run 结算一次 | 身份、`RunId`、结果、停止原因、错误列表、实例级故障、结算后的 `AgentState`、这次 Run 的用量（`usage`）、这次 Run 的输入来源（`input_origin`：用户提交，或插件生成） |

`session.state_changed`、`session.idle`、`session.completed` 和 `session.error` 不是运行时事件：它们由 bootstrap 的映射层从 `agent-runtime/agent.status_changed` 和 `agent-runtime/agent.completed` 转换得到，对外的顺序见 [Agent Runtime 事件设计](../agent-runtime-events.md) 第 7 节。

- 顺序：一次运行里先发 `agent-runtime/agent.*`/`agent-runtime/loop.*` 的迁移事件，再发 `agent-runtime/agent.status_changed`，结算事件 `agent-runtime/agent.completed` 在状态事件之前；映射出的 `session.*` 事件的顺序以 [Agent Runtime 事件设计](../agent-runtime-events.md) 第 7 节为准。
- 映射出的 `session.completed` 的 `reason`：`Completed`/`Stopped` → `completed`；`Interrupted`/abort → `aborted`；`Failed` → `failed`。
- 事件不带运行时分配的 id；全部在释放实例状态锁后发布。
- `Disposed` 终态只发 `agent-runtime/agent.disposed`，不补对外状态变化。

日志建议字段：`runtime_id`、`session_id`、`agent_instance_id`、`run_id`、`submission_id`、`queue_depth`、`status`、`outcome`、`error_code`、`duration`；默认不记录完整输入与敏感上下文。

### 9.3 等待与完成记录

```rust
pub struct SubmissionReport {
    pub submission_id: SubmissionId,
    pub run_id: Option<RunId>,
    pub outcome: SubmissionOutcome,
    pub abort_requested: bool,
    pub errors: Vec<AgentError>,
}

pub enum SubmissionOutcome {
    Executed(RunReport),
    CancelledBeforeStart,
    NotProcessed(NotProcessedReason),
}

pub enum NotProcessedReason {
    Failed { run_id: RunId, errors: Vec<LoopError> },
    StartFailed,
    Faulted,
    Closing,
}
```

等待在实例内完成：`wait` 先查 `settled_reports`，命中直接返回；未命中则在同一把锁内注册 `report_waiters`，避免"先查后注册"错过终态。终态保留量与 TTL 可配置；过期返回 `ReportExpired`，未知标识返回 `UnknownId`，都不解释成成功。`wait_run` 只在存在 `RunReport` 时返回报告；该 Run 因 `create` 失败或 panic 没有报告时，分别返回 `LoopCreateFailed` / `WorkerFaulted`，不以伪造报告冒充成功。`wait_idle` 只能等待"当前派生状态为 Idle"，可能错过短暂空闲，不能用于判断特定输入完成。

## 10. 配置与错误模型

```rust
pub struct RuntimeConfig {
    pub max_instances: usize,
    pub max_pending_inputs: usize,
    pub creation_timeout: Duration,
    pub drain_timeout: Duration,
    pub outcome_retention: Duration,
    pub outcome_capacity: usize,
    pub default_model: ModelRef,
    pub default_tool_policy: ToolPolicy,     // 默认 allow = None、deny 为空
}

pub enum AgentError {
    InvalidInput, ConfigError,
    NotFound, Closing, ClosingDuringCreation, Disposed, RuntimeClosed,
    InstanceLimit, QueueFull, CreationTimeout, CreationInterrupted,
    WorkerFaulted, InstanceFaulted,
    LoopCreateFailed,
    SessionUnavailable, SessionLoadFailed, SessionCreateFailed, SessionNotFound,
    AgentOptionsConflict,
    StaleInstance, StaleReport,
    CleanupTimeout, ReportExpired, UnknownId,
    CancelledBeforeStart,
}
```

`WorkerFaulted` 表示 worker 任务 panic / join 失败（或 `run()` 抛出 `JoinError`）；`InstanceFaulted` 表示实例已处于 `Faulted` 子态，拒绝新输入。两者都保留实例与映射，等待 `dispose` 收敛，绝不静默重建同名实例。`LoopCreateFailed` 表示 `LoopFactory::create` 返回 `LoopCreateError`：该输入未进入 Loop，实例不受影响。`CreationInterrupted` 表示会话准备期间创建占位被撤销（例如创建者被丢弃或 Runtime 开始关闭），输入未进入实例。`StaleReport` 表示 `LoopReport` 的身份字段与当前 Run / 实例不一致，按迟到结果丢弃并置 fault。`CancelledBeforeStart` 表示输入在进入 Loop 前被取消。`creation_timeout` 只约束**会话准备**的时长（V2 的实例构造是本地同步动作，不在计时内），`drain_timeout` 约束 `dispose` / `shutdown` 等待 worker 退出的时长。

`RuntimeConfig.default_model` 是契约保留字段：Runtime 不再读取它，`AgentOptions.model` 缺省时保持 `None`，`validate_runtime_config` 也不校验该字段。模型选择交给模型服务：Loop 的模型请求仅在模型存在时提交目标（`PrepareCallOptions.target`），未指定模型时不提交目标，由模型服务按会话选择或部署默认值解析。

| Rust 错误 | 对外错误码 | 场景 |
|---|---|---|
| `InvalidInput` | `agent.runtime.invalid_input` | 必填缺失、身份自引用、显式模型缺 provider / model、附件格式非法 |
| `ConfigError` | `agent.runtime.config_error` | 实例限额、超时或终态保留等运行时配置非法 |
| `NotFound` | `agent.runtime.instance_not_found` | 按 `sessionId` 找不到实例 |
| `Closing` / `Disposed` | `agent.runtime.instance_closing` / `.disposed` | 实例已进入关闭或已关闭 |
| `RuntimeClosed` | `agent.runtime.shutting_down` | Runtime 门禁已关闭 |
| `InstanceLimit` / `QueueFull` | `agent.runtime.instance_limit` / `.queue_full` | 容量拒绝 |
| `CreationTimeout` | `agent.runtime.creation_timeout` | 会话准备超过 `creation_timeout` |
| `CreationInterrupted` | `agent.runtime.creation_interrupted` | 会话准备期间创建占位被撤销 |
| `ClosingDuringCreation` | `agent.runtime.instance_closing` | 实例在发布前已被关闭 |
| `SessionUnavailable` / `SessionLoadFailed` / `SessionCreateFailed` | `agent.runtime.session_unavailable` / `.session_load_failed` / `.session_create_failed` | 查询、恢复或创建会话失败 |
| `SessionNotFound` | `agent.runtime.session_not_found` | 复用已有实例时查询到会话不存在 |
| `AgentOptionsConflict` | `agent.runtime.options_conflict` | 同 Session 实例身份不一致（其余字段由准入阶段刷新） |
| `StaleInstance` | `agent.runtime.stale_instance` | 旧实例句柄或代际过期 |
| `StaleReport` | `agent.runtime.stale_report` | `LoopReport` 身份字段与当前 Run 不一致 |
| `LoopCreateFailed` | `agent.runtime.loop_create_failed` | `LoopFactory::create` 失败，输入未进入 Loop |
| `CancelledBeforeStart` | `agent.runtime.cancelled_before_start` | 输入在进入 Loop 前被取消 |
| `CleanupTimeout` | `agent.runtime.cleanup_timeout` | Dispose / Shutdown 清理超时 |
| `WorkerFaulted` / `InstanceFaulted` | `agent.runtime.worker_faulted` / `.instance_faulted` | worker panic / 实例已被标记为不可用 |
| `ReportExpired` / `UnknownId` | `agent.runtime.report_expired` / `.unknown_id` | 完成记录已回收或标识未知 |

错误只透出分类、稳定的对外码和关联标识，原始依赖细节留在内部诊断。所有错误都是"对本次调用的确定回答"：不存在既没有错误也没有终态的被受理输入。

`SessionUnavailable` 是「本次输入需要的服务或会话暂时不可用」的兜底分类，本身不携带原因。每个产生点在返回之前写一条正文固定为 `session_unavailable` 的 WARN 日志，用 `reason` 给出稳定原因、`session_id` 给归属；能取到上游对象时再带 `error`（框架查找／服务调用／恢复端口错误）或 `code` / `message`（内核错误）。稳定原因：

| `reason` | 产生点 |
|---|---|
| `model_profile_service_unavailable` / `model_profile_service_call_failed` | 模型档案服务取不到／调用代次失效 |
| `model_profile_lookup_missing` / `model_profile_unknown` | 会话已登记档案但查不到绑定，或绑定指向的档案已下线 |
| `model_profile_catalog_unavailable` / `model_profile_principal_unauthorized` | 档案没有可用的模型目录／档案不属于当前主体 |
| `context_service_unavailable` / `context_service_call_failed` | 新实例准备会话时取不到上下文服务／调用代次失效 |
| `recovery_service_call_failed` / `recovery_api_failed` | 恢复端口调用失败／恢复 API 自身失败 |
| `recovery_claim_missing` / `recovery_phase_unexpected` | 认领恢复键却查不到执行边界／恢复阶段与运行时判断不一致 |
| `run_checkpoint_failed` | worker 开始执行前写恢复检查点失败 |
| `kernel_error_mapped` | 内核可用性错误（`NotReady` 等）在门面被映射成会话不可用 |
| `run_store_read_seam_missing` | 组装终态报告时缺少只读 RunStore 接缝 |

这些日志是定位「为什么报会话不可用」的唯一入口：错误码不区分上述原因，调用方只拿得到稳定错误码。
