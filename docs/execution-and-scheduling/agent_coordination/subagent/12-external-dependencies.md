# Agent协同 · 子代理设计：外部依赖（依赖总览与详细说明）

> 本文是 [Agent协同 · 子代理（Subagent）设计](../subagent.md) 的一部分，包含原设计文档的第 3.1.6.11 节的「1. 依赖总览」与「2. 详细依赖说明」。各章内容原样保留，章节编号沿用拆分前的设计文档。

## 3.1.6.11 外部依赖

### 1. 依赖总览

子代理子模块依赖以下外部插件/trait（均通过依赖注入，不反向依赖宿主/内核）：

| 依赖模块 | 类型 | 用途 |
|---------|------|------|
| ToolRuntimeService（插件 ID：tool_runtime） | 上游服务 | 工具注册（`ToolCatalog`）与执行（`ToolGateway`）、guard/审批绑定 |
| SessionService（插件 ID：session_management） | 上游服务 | `create_session/open_session/close_session/delete_session/get_session_messages`；继承型子代理经它的 `SessionApi::fork_session` 分叉（**不再依赖**旧的 `SessionForkService`） |
| AgentRuntimeService（插件 ID：agent_runtime） | 上游服务 | `run_agent/wait_submission/status/list/abort/dispose`；`status` 读取 `interactive`（契约已落地，§5.7） |
| 任务运行时端口 `TaskRuntimePort`（本仓契约 crate `ports.rs`；服务槽 `TaskJobsService` 在契约仓 `task-jobs-contracts`） | 上游服务（必需依赖）+ 本仓端口 | `is_available` / `register`（返回回执）/ `progress` / `finish` / `stop`；`task-jobs` 服务是 `inject` 里的必需依赖，插件内由 `ports/task_jobs.rs::TaskJobsRuntime` 适配，缺席时代次停在 `Pending`、不进入装配 |
| 事件发布（Cordis `ctx.emit` + bootstrap `EventMapping`） | 上游机制 | `task.*` 由任务注册表（`codeagent-plugin-task-jobs`）发射并已映射；本插件只发 13 类 `team.*`，见 §2.3 |
| 权限与审批（authorization_and_approval / permission） | 上游服务 | 工具调用审批、会话权限模式，见 §2.2 |
| SubagentCatalogService（插件 ID：subagent_management） | 上游服务 | 代理定义目录 `get/list`；来源/优先级/内置与解析均由它负责（§2.7，已实现） |
| ModelSelector（服务 `codeagent.model.selection`） | 上游服务 | 模型别名 `resolve_role` / 会话 `current`（§2.7） |
| SettingsProvider（插件 ID：configuration_and_feature_flags） | 上游服务 | 配置加载（门控阈值等） |
| WorkspaceProvider（插件 ID：core_primitives） | 上游服务 | 可选隔离（会话工作区） |

### 2. 详细依赖说明

#### 2.1 工具运行时：ToolRuntimeService（插件 ID：tool_runtime，含工具注册与执行）

子代理作为**一个工具**注册到 Tool Runtime，但注册方式是“`ToolCatalog::register` + `ToolDefinition` 内嵌 executor”，不是实现
`ToolExecutor::execute(calls)` 管线。`agent-loop` 的工具阶段由 Loop 统一走
`prepare → execution_mode → invoke`，其中 `invoke` 落到 `Agent` 工具定义自带的执行体，再由它调用
`Subagent::dispatch()`。

**依赖的对外方法**：

| 方法 | 入参 | 返回值 | 调用时机 | 说明 |
|------|------|--------|---------|------|
| `register` | `scope: &ScopeKey`, `definition: ToolDefinition`, `options: ToolRegistrationOptions` | `Result<ToolRegistration, ToolRuntimeError>` | `apply` | 注册四个工具定义（执行体在定义内，无独立执行绑定） |
| `unregister` | `&ToolRegistration` | `Result<bool, ToolRuntimeError>` | defer 第一步 | 先撤注册面，新的调用不再被受理 |
| `drain_registration` | `&ToolRegistration` | `ToolRuntimeFuture<()>` | defer 第二步 | 排空已受理的在途调用（`drain_execution` 只用于 around/delegate 绑定，本插件不用） |
| `schemas` / `lookup` | 查询参数 / `ToolAccessPolicy` | 工具 schema 快照 / `Option<ToolInfo>` | 派发时裁剪子代理工具能力 | 只读查询，不授权 |
| `prepare` | `ToolCall`, `ToolCallContext` | `ToolPreparation`（`Ready(ToolPreparedCall)` / `Finished(result)`） | 每次模型发起工具调用 | 校验名称、参数与策略，产出准备凭据 |
| `execution_mode` | `&ToolPreparedCall` | `Result<ToolExecutionMode, ToolRuntimeError>` | 准备后 | `Parallel` 可与其他调用并发；`Exclusive` 必须独占（`TeamCreate` 用 `Exclusive`） |
| `invoke` | `ToolPreparedCall` | `Arc<ToolInvocationResult>` | 执行 | 真正执行工具；`ToolRuntimeError::Cancelled` 映射为取消 |
| `reject` | `ToolCall`, `ToolCallContext`, `ToolRuntimeError` | `Arc<ToolInvocationResult>` | 拒绝路径 | 统一的结果出口 |
| `register_guard` / `register_before` / `register_after` / `register_ask` / `register_rewrite` | 对应绑定 | 注册回执 | warmup（权限/审批插件注入） | guard 只能拒绝，不能放行；审批走 ask 绑定 |

**权限与身份**：工具调用者身份由 Loop 用 `(agent_context.agent_id, LoopInput.session_id)` 铸造
`TrustedCaller`，白/黑名单来自 `AgentOptions.tool_policy`；子代理每次工具调用都重新走这条链，
父级此前的批准不构成免检依据。

**工具注册时序图——`Agent` 工具注册到 Tool Runtime**：

```mermaid
sequenceDiagram
    participant PL as 插件加载器
    participant SG as 协同插件（apply）
    participant TRT as ToolRuntimeService
    participant REG as 工具注册表

    Note over PL,SG: apply 阶段
    PL->>SG: apply(ctx, config)
    SG->>SG: 构造 ToolDefinition(name="Agent"/"TeamCreate"/"TeamDelete"/"SendMessage")
    SG->>TRT: register(scope, definition, options)
    TRT->>REG: 写入工具定义
    REG-->>TRT: 注册成功
    TRT-->>SG: ToolRegistration（留着给 defer 用）

    Note over PL,SG: 运行时
    Note over TRT: Loop 工具阶段按名 lookup + prepare
    TRT->>SG: invoke → Agent 工具执行体 → Subagent::dispatch()

    Note over PL,SG: 代次清理（一个有序 defer）
    PL->>SG: defer 回调
    SG->>TRT: unregister(&ToolRegistration)
    SG->>TRT: drain_registration(&ToolRegistration)
    TRT->>REG: 移除工具并排空在途调用
```

**工具注册关键点**：

1. **`apply` 注册、defer 注销**：注册回执（`ToolRegistration`）留着给清理用；defer 内先
   `unregister(&ToolRegistration)` 再 `drain_registration(&ToolRegistration)`（不是 `drain_execution`）。
2. **工具定义不含 checkPermissions**：权限在 Tool Runtime 的 guard/审批绑定里裁决；子代理只提供身份与
   `tool_policy`，不实现工具级自检。
3. **管线由 Loop 提供**：`prepare/execution_mode/invoke` 由 agent-runtime 的 Loop 在 ToolExecution 阶段调用，
   子代理不参与“管线 prepare/complete”的实现。
4. **并发语义**：`execution_mode` 决定同批调用能否并行；没有全局“并行工具调用上限”常量，子代理不另设。

#### 2.1.1 任务运行时：任务注册表（`TaskJobsService`，已落地）

**状态（2026-12-09）**：任务注册表已落地，实现是 `crates/core/plugins/task-jobs`
（包 `codeagent-plugin-task-jobs`）。它的 Cordis 服务槽**在契约仓 `task-jobs-contracts::services`**：

```rust
/// 注册表对外发布的服务槽；只持有端口，不实现注册表语义。
pub struct TaskJobsService(pub Arc<dyn TaskJobs>);

impl TaskJobsService {
    pub fn new(registry: Arc<dyn TaskJobs>) -> Self;
    pub fn registry(&self) -> &Arc<dyn TaskJobs>;
}

impl cordis_rs::Service for TaskJobsService {
    const NAME: &'static str = "codeagent.execution.task-jobs";
}
```

槽放在契约 crate 是边界门禁的要求：协同插件只允许依赖契约 crate，不能在插件里
`use codeagent_plugin_task_jobs::…`；`task-jobs` 插件 crate 只重导出这个槽（`plugin/jobs/record.rs`）。
协同插件的 `inject` 用 `.require::<TaskJobsService>()` 声明它与另外八个上游服务并列，属于**必需依赖**。

**协同层的端口**（`crates/core/contracts/agent-coordination-contracts/src/ports.rs`，本仓）：

```rust
/// 子代理与团队只依赖这几个入口；实现是插件内的适配器（`ports/task_jobs.rs`）。
/// 端口是**同步**的：只做台账写入与状态推进，不做执行等待，因此不用 BoxFuture。
pub trait TaskRuntimePort: Send + Sync {
    /// 是否可用；不可用时后台请求降级、继承型拒绝（能力探测，只读）。
    fn is_available(&self) -> bool;
    /// 登记一次任务并占用配额；回执带句柄与输出位置。
    fn register(&self, registration: TaskRegistration)
        -> Result<TaskRegistrationReceipt, TaskError>;
    /// 每轮上报进度；登记簿只据此判活与刷新展示，不改终态。
    fn progress(&self, handle: &TaskHandle, progress: TaskProgress)
        -> Result<TaskStatus, TaskError>;
    /// 以终态结算（只有 Completion/Failed 两种；终止不走这里）。
    fn finish(&self, handle: &TaskHandle, result: TaskTerminalResult)
        -> Result<TaskStatus, TaskError>;
    /// 请求终止（按 CancelOrigin 区分来源）。
    fn stop(&self, task_id: &TaskId, origin: CancelOrigin) -> Result<TaskStatus, TaskError>;
}
```

**形状与旧稿的差异（这是对旧稿的订正，不要按旧稿"补回去"）**：

| 旧稿 | 本轮实现 | 原因 |
|---|---|---|
| `register -> TaskHandle` | `register -> TaskRegistrationReceipt { handle, output: Option<OutputRef> }` | 输出位置由登记簿在启动闭包里创建，随回执一并给出；不再需要单独取一次 |
| `mark_running(handle)` | **删除** | 登记簿受理即 `Running`，没有 `Pending` 中间态 |
| `output_ref(handle)` | **删除** | 合并进 `register` 回执 |
| `TaskSnapshot { revision, .. }` | **删除**；`progress`/`finish`/`stop` 直接返回 `TaskStatus` | 登记簿没有状态版本号 |
| `TaskStatus::{Pending, Stalled}` | **删除**；只有 `Running/Completed/Failed/Stopped` | 登记即运行；停滞是判活派生的内部标记，不是对外状态 |
| `TerminalReceipt` / `StopReceipt` | **删除**；`finish` 返回请求的终态，`stop` 返回 `Stopped` 或当前终态 | 登记簿 `finish` 无返回值；被并发终止时它保留被终止的终态 |
| `QuotaReservation` 作为入参 | **删除** | 配额在 `start` 内一次性结算，端口不表达预留对象 |
| `TaskError::Conflict` | **删除**；只有 `Unavailable` / `NotFound{task_id}` / `QuotaExhausted` / `InvalidInput{detail}` | 并发改动不是可区分的错误 |
| `TaskTerminalStatus::{Completed, Failed, Stopped}` | **只有 `Completed` / `Failed`** | 终止只经 `stop()` 表达，`Stopped` 不会出现在结算里 |
| `TaskRegistration.owner_session_id = 子会话` | **父/leader 会话** | 见下方"任务所有制" |

`TaskRegistration` 的字段（`ports.rs`）：`kind`（恒 `LocalAgent`）、`description`、
`root_session_id`（只作诊断）、`owner_session_id`（**父/leader 会话**，登记簿的 `owner`）、
`parent_session_id`（直接父会话）、`tool_call`（`Option<ToolCallRef>`，当前恒 `None`）、
`counts_as_subagent`（子代理 `true`、团队成员 `false`）。`TaskProgress` 只有 `round` 与
`last_tool`（服务端等价的 `ProgressReport` 没有轮次字段，适配器丢弃 `round`）。

**任务所有制（刻意改正，§7.3）**：`owner` 是**父会话/leader 会话**，不是子会话。因此
`task.*` 的 `sessionID` 落在父会话（父级界面能收到）、`list(父会话)` 看得到自己派生的任务、
并发配额记在父会话名下、关闭父会话会清理其全部子代理任务。

**适配器（`src/ports/task_jobs.rs::TaskJobsRuntime`，持有 `Arc<dyn TaskJobs>`）**：

| 端口 | 登记簿 |
|---|---|
| `is_available` | 恒 `true`：构造适配器就是"注册表在位"的证据 |
| `register` | `JobSpec { kind: Managed, label: description, owner: owner_session_id, parent_session_id, owning_turn: None, tool_call, termination: Unsupported, cancel: None, output: Append, output_limit: None, liveness: ActivityObserved, counts_as_subagent }`；启动闭包只把 `LaunchContext.output_path` 存进回执 |
| `progress` | `ProgressReport { last_tool_name, description: None, usage: None, summary: None }`；返回 `Running`。生产调用方是 `subagent/execution/task/progress.rs::SubagentProgress`（三种子代理形态都登记）：它按 `loop.stage` 的 `TurnEnd` 逐轮上报，`last_tool_name` 取本轮最后一次 `loop.tool_call_completed` 的工具名；端口的 `round` 在登记簿没有对应字段，适配器丢弃 |
| `finish` | 先 `append(摘要 + '\n')`（失败只记 WARN），再 `finish(Terminal::Completed|Failed, 摘要)`；用量被丢弃（登记簿没有该字段） |
| `stop` | `Parent/User → StopCause::User`；`Shutdown/Crash → StopCause::System`；`AlreadyStopping → Running`；登记簿以 `UnsupportedType` 拒绝时先 `finish(Failed, "terminated by caller")` 再返回 `Failed`（见下方“协调任务的终止口径”） |
| 状态 | `Foreground/Running/Stopping → Running`、`Completed → Completed`、`Failed → Failed`、`Terminated → Stopped` |
| 错误 | `NotFound → NotFound`、`QuotaExceeded → QuotaExhausted`、`InvalidSpec → InvalidInput`、其余（含 `Unavailable`）→ `Unavailable` |

**协调任务的终止口径（2026-12-09 起）**：后台/继承型子代理与团队成员轮次登记时声明
`Termination::Unsupported`、`cancel: None`——登记簿没有可以与执行层融合的取消对象，谎称
`CancelClosure` 会让通用取消接口把任务写成 `Terminated`，而 Run 继续消耗 token（见
`subagent/09-events-and-control.md` §4.1）。因此：

- **通用取消**（`POST /api/v2/task/{taskId}/cancel`、`TaskStop`）对协调任务返回
  `UnsupportedType`，任务记录保持原状态，Run 不受影响；
- **协同插件自己的终止/删除路径**（`Subagent::terminate`、成员终止、团队关闭/解散）先
  `abort`/`dispose`，再调用适配器 `stop`；适配器拿到 `UnsupportedType` 后按
  `finish(Failed, "terminated by caller")` 补一次结算，任务记录因此离开 `Running`；
- **已知后果（不是回归）**：登记簿没有“被调用方终止”（cancelled by caller）的终态，`Terminal`
  只有 `Completed`/`Failed`，所以协调侧终止会把任务记为 `Failed`、摘要 `terminated by caller`，
  而派发记录/成员名册仍按 `Terminated` 收场。严格一致需要 `task-jobs` 契约新增一个取消/终止
  操作（或对应终态）；在那之前两套台账的终态词汇**刻意不同**，查询方不要互相映射。

**降级与接线（本轮实际行为）**：

| 场景 | 行为 |
|------|------|
| `TaskJobsService` 缺席 | 属于**必需依赖**：协同插件的代次停在 `Pending`、不进入 `apply`，不发布 `AgentCoordinationService` / `SubagentMetadataService`、不注册任何工具与 REST；`DisabledTaskRuntime` 桩及其单测已删除，因此**不存在**“后台请求降级为同步执行、继承型在分叉前拒绝”的装配形态 |
| 服务在位（生产唯一形态） | 后台子代理与继承型登记真实任务后立即返回；终态由**在途 activation 表**（`subagent/execution/activation.rs`）等待 `wait_submission` 后 `finish` 结算，任务不会停在 `Running` |
| 已探测可用、登记却被拒 | **不降级**（会重走建会话/分叉），按任务真实失败报出 |
| `start` 返回 `QuotaExceeded` | 按"并发超限"报出，不降级、不建会话 |
| 监控等不到终态 | 按 `Failed` 结算并记 WARN；终止方已认领时记录写 `Terminated`，任务由 `stop` 收场 |

**输出位置口径（C7）**：权威输出是**子会话转录**；任务登记簿的输出文件只作面板与 `TaskOutput`
的引用入口。后台结果的 `output_path` 必须来自登记回执（后台结果字段必填，回执没有输出即按
起步失败结算并报错），继承型结果没有输出字段（位置随任务台账查询）。`BackgroundResult.output_path`
（任务输出）与 `SubagentResult.output_path`（子会话转录）是两回事，wire 的 `outputFile` 处要标注。

**TODO（本轮不做）**：

1. 通知去重/预算：去重已由登记簿"首个终态生效"保证；**每轮预算**（5 条 / 32000 字符）需要附件注入侧按轮计数。
2. 任务归档库恢复的 HTTP 入口：本轮恢复路由采用子代理语义（§7.7），归档恢复能力仍留在 `task-jobs` 内部。


#### 2.2 权限与审批（Tool Runtime guard + 审批插件）

**没有 `PermissionDecision` trait**（旧稿假设不存在）。权限分两层，均由工具/权限插件裁决，
子代理只提供身份与工具策略：

| 权限层 | 在哪 | 谁提供决策 | 做什么 |
|------|------|-----------|--------|
| 父级调 subagent 这一次 | Tool Runtime `prepare` → guard/审批 | `authorization_and_approval` 注册的 guard/ask 绑定 + `permission` 服务 | 校验这次工具调用是否放行；subagent 不声明权限规则 |
| 子代理内部每次工具调用 | agent_runtime 的 Loop（ToolExecution 阶段） | Tool Runtime guard/审批链 | Loop 用 `(子代理 agent_id, 子会话 id)` 铸造 `TrustedCaller`，白/黑名单来自 `AgentOptions.tool_policy` |

**关键结论**：

1. **后台无界面 = ask 绑定无应答方 → 拒绝**。不引入"自动决策钩子"，不得默认放行。
2. **父级已批准不复用**：子代理每次调用都以自己的身份重新走 guard/审批。
3. **权限模式**：通过 `create_session` 的 `permission_mode` 设到子会话；枚举与 `permission` 插件的
   `builtin_mode_label` 一致：`default / acceptEdits / plan / auto / bypassPermissions / dontAsk`。
   定义里声明了 `permissionMode` 时优先，未声明继承父会话模式。
4. **审批服务**：`permission` 提供会话模式查询/切换（`codeagent.permission.session_mode[.query]`），
   审批请求/回复由 `authorization_and_approval` 与 `permission-approval` 承担；子代理不直接调用审批 API。
5. **恢复后仍逐次判定**：恢复只是新的 `run_agent`，工具调用照常走 guard/审批。

**TODO**：逐档核对 6 个模式在 `permission` 实现里的语义（尤其 `bypassPermissions`/`dontAsk` 在后台会话的可用性）；
确定"父会话模式 → 子会话模式"的继承规则是否需要写进 `CreateSessionParams`。

#### 2.3 事件发布（已落地）

**状态（2026-12-09）**：`task.*` 四类事件由**任务注册表**（`codeagent-plugin-task-jobs`，
`src/plugin/jobs/events.rs`）声明并发射，bootstrap 的 `service/startup.rs::task_event_mappings`
已注册 4 条映射；子代理不自定义 EventBus/TaskEventPublisher，只在登记、进度、结算与终止处调用
端口。同步子代理不登记任务，因此不产生 `task.*`。

团队侧 13 类 `team.*` 事件**已声明、5 类已发射**：声明在
`agent-coordination-contracts::team::events`，唯一发射出口是插件内的 `team::events::TeamEventSink`，
公开投影在插件自己的 `src/plugin/public_events.rs`（登记时自动写事件目录）。其余 8 类缺事实来源，
未发射、未登记，条件见 [团队 SSE 事件与映射](../team/13-events-and-sse.md)。`task.*`（4 类）不受影响，
仍由 `task-jobs` 插件声明、发射并在 bootstrap 注册映射。

**剩余 TODO**：

1. 通知**预算**（每轮条数/字符）需要附件注入侧按轮计数，本轮未做（去重已由登记簿"首个终态生效"保证）。
2. 子会话的 `message.part.*` 是否转发到父会话流：当前按 sessionID 路由，子会话增量不进入父会话流。
3. 恢复不再有"复用原编号/isRecovery"概念（`run_agent` 每次生成新的 submission/run）。

#### 2.4 SettingsProvider（配置管理，插件 ID：configuration_and_feature_flags）

**依赖的接口方法**：

| 方法 | 入参 | 返回值 | 调用时机 | 说明 |
|---------|------|--------|---------|------|
| `get_settings` | cwd: &Path | `Settings`（含门控阈值/容量参数/开关） | warmup 时加载门控阈值/容量参数/开关 | 读取配置 |
| `get_settings_file_path` | source: Source, cwd: &Path | `PathBuf`（配置文件路径） | 代理定义写盘时 | 解析配置文件路径 |
| `write_settings` | cwd: &Path, settings: Settings | `Result<()>` | 代理定义写盘时 | 持久化配置 |
| `get_data_dir` | cwd: &Path, kind: DataDirKind | `PathBuf`（数据目录路径） | 子代理会话记录目录定位 | 解析数据目录路径 |
| 维度 | 说明 |
|------|------|
| 调用时机 | warmup 时加载配置；代理定义写盘时持久化 |
| 数据流向 | `get_settings`/`get_data_dir` 注入路径 → 子代理读写配置 |

**子代理场景下的调用说明**：

| 场景 | 调用的方法 | 说明 |
|------|---------|------|
| 派发阶段 | `get_settings` | 读取门控阈值（CODEAGENT_MAX_NESTED_AGENT_DEPTH=5 / CODEAGENT_MAX_RUNNING_SUBAGENTS_PER_SESSION=10 / CODEAGENT3_DISABLE_BACKGROUND_TASKS） |
| 派发阶段 | `get_data_dir` | 定位子代理会话目录（子会话转录存储位置） |
| 恢复阶段 | `get_data_dir` | 定位子会话目录，读取子会话转录重建上下文 |

> 注：代理定义的发现/解析/同名裁决由 `subagent_management` 的 catalog 负责（见 §2.7），不由 SettingsProvider 负责；定义文件的读写在 catalog 内部完成。

#### 2.5 SessionService（会话；分叉经 `SessionApi::fork_session`）

子代理的**身份与上下文都来自会话**：普通子代理 `create_session` 时显式指定 `session_id = agent_id`
并挂到父会话下；继承型 fork 经 **`SessionService` 的 `SessionApi::fork_session`** 从父会话分叉，
返回的新会话 ID 即子代理 ID。**不再依赖旧的 `SessionForkService`**（它只是同能力的旧轻量入口，
本插件不解析、不注册它）；分叉实现由 `session-management` 提供（`codeagent/session/fork.rs`）。
因此本模块消费的是会话的创建、分叉、查询与转录读取，而不是旧的 `register_cleanup/get_session`。

**依赖的接口方法**（服务槽 `codeagent.context.session`）：

| 方法 | 入参 | 返回值 | 调用时机 | 说明 |
|---------|------|--------|---------|------|
| `create_session` | `CreateSessionParams`（`session_id`、`parent_session_id`、`cwd`、`agent`、`permission_mode`、`model`、`workspace_id`、`params` 等） | `Result<SessionHandle, SessionError>` | 普通子代理派发前 | `session_id` 传 `agent_id`（UUID），`parent_session_id` 传父会话；返回 `SessionHandle{context, generation}` |
| `open_session` | `session_id`、`cwd?` | `Result<SessionHandle, SessionError>` | 恢复/续命 | 恢复不是新建；转录不存在返回 `NotFound` |
| `close_session` | `session_id` | `Result<CloseReport, SessionError>` | 子代理收尾 | 租约归零才 dispose；失败返回 `CloseIncomplete` 并附报告 |
| `delete_session` | `session_id` | `Result<(), SessionError>` | 显式清理 | 关会话 + 删元数据 + 删转录；父会话删除**不自动**级联子会话 |
| `get_session_messages` | `session_id`、`revision?` | `Result<MessageView, SessionError>` | 恢复重建 | 读取会话消息视图（子代理自己的会话转录） |
| `api.fork_session` | `&SessionId`、`ForkOptions { mode, agent_id, at_anchor, custom_title, full, disable_persistence }` | `Result<ForkOutcome, ForkError>` | 继承型 / 静默 fork 派发前 | 复制可达消息并登记新会话；继承型 `disable_persistence: false`（要能按会话回溯），静默型 `true`（子会话只存在于内存，不写转录与 init 条目）；`ForkOutcome.parent_session_id` 必须等于请求里的父会话，否则按实现违约报 `Internal` |

**关键约束**

1. 会话 ID 必须是 36 位 UUID 形状；`session_id = agent_id` 要求 agent ID 生成器产出 UUID，
   且 `agent_id != parent_agent_id`（Runtime 对 `parent_agent_id == agent_id` 直接 `InvalidInput`）。
2. `create_session` 遇到已存在的 `session_id` 返回 `AlreadyExists`；派发层需先查重或重新生成。
3. 子会话默认不进入导出（`CODEAGENT3_EXPORT_SUBAGENTS` 控制，当前未实现），会话列表/统计需按
   `parent_id` 标注或过滤，避免把子代理会话当成用户会话。
4. 父会话删除/关闭时，子会话不会自动清理：由子代理插件经 `list_children` 找到子会话并逐个
   `delete_session`，失败按“保留并记 WARN、不阻塞父级”处理。
5. 继承型 fork 的实参是 `ForkOptions { mode: Clone, agent_id: None, at_anchor: None,
   custom_title: None, full: None }`：在最新消息处分叉、只复制最后一个压缩边界之后的上下文；
   `agent_id` **刻意留空**——传 `Some` 会让转录以子代理形态落到源会话的 `subagents/` 下，
   不再是可被会话服务直接驱动的会话。分叉不可撤销：之后任何失败都留下孤儿会话，本层只报错、不回滚。

#### 2.6 隔离工作副本（`session-worktree`）

> **实现状态：✅ 已落地。** 协同层不依赖某个“工作区插件”，而是经
> `agent_coordination_contracts::workspace::SubagentWorkspacePort` 访问会话的 `session-worktree`
> 服务（`codeagent.context.session-worktree`，由 session-management 发布，适配器在
> `ports/session_worktree.rs`）。宿主没有该服务时注入 `DisabledWorkspace`：请求隔离的派发在任何
> 会话动作之前被拒绝，未请求隔离的派发不受影响。
>
> 继承型 fork **默认不隔离**，子代理沿用父会话的工作目录；只有派发显式请求隔离
> （`DispatchInput::isolation`）才建立副本。副本沿用 `agent-*` 抛弃式命名，因此也在陈旧清理的
> 白名单里。

**端口方法**：

| 方法 | 入参 | 返回值 | 调用时机 | 实现映射 |
|------|------|--------|---------|------|
| `is_available` | — | `bool` | 建会话/分叉**之前** | 服务在位即 `true` |
| `create` | `session_id` | `Result<WorkspaceLease{path, branch}>` | 子会话建好之后 | `create_worktree_session(session_id, None)`（hook 优先，失败回退 `git worktree add`，并传播本地配置） |
| `release` | `lease` | `Result<WorkspaceRelease{Removed, Kept}>` | 运行收场后 | `exit_worktree(Remove, discard_changes = false)`；`WriteConflict`（有未提交或未合并提交）翻译成 `Kept` |

**调用说明**：

| 场景 | 行为 |
|------|------|
| 派发阶段（显式请求隔离） | 能力检查先于建会话/分叉；子会话建好后建立副本并把子会话工作目录切进去；路径写进 `agent-<id>.meta.json` 的 `worktreePath`。建立失败按派发失败报出，**不回退**共享工作目录 |
| 终态阶段 | 无未提交变更则删除目录与分支；有变更则保留，交给父级或用户处理。收尾失败只记 WARN，不改写已经成立的派发结果 |
| 运行没有开始 | 登记被拒、提交失败等失败路径由执行层自己收尾，不留无人认领的目录 |
| 取消 | 监控被取消时不收尾：运行可能仍在推进，副本留给陈旧清理 |
| 默认（未请求隔离） | 完全不碰工作副本；`InheritedResult.workspace_path`/`workspace_branch` 为 `None`（两字段同时有值或同时为空） |
| 同步/后台形态 | 同样生效；结果契约没有工作区字段，路径按子会话元数据与子会话查询 |
| 恢复续跑 | 恢复路径**不重新建立**副本：按终态规则保留下来的副本仍在子会话工作目录里，续跑沿用；已清理的（无变更）续跑回到原目录。需要重新隔离时由调用方再次请求 |

#### 2.7 subagent-management（子代理定义目录，插件 ID：subagent_management）

**归属**：代理定义的发现、解析、同名裁决、内置定义和写盘全部由 `subagent_management` 提供
（`tools-and-extensions` 域），对外发布 `SubagentCatalogService`（服务 `codeagent.subagent.catalog`）。
子代理派发层是**纯消费者**：`catalog.get(agent_type)` / `catalog.list()`；不再有 activeAgents 快照注入，
也不在本模块缓存定义（文件来源每次查询重新扫描）。

**已实现的事实**：

- **来源与优先级**：`Builtin > Plugin > Project > User`；同一来源内 `priority()` 降序、再按注册顺序。
- **目录**：项目级 `<cwd>/.cac/agents`、用户级 `~/.cac/agents`；只读直接存放的 `.md`，frontmatter 的 `name`
  是标识，正文是 `system_prompt`；子目录、其它扩展名、符号链接忽略；非法/超限定义跳过并记 WARN。
- **内置**：`general-purpose`/`Explore`/`Plan` 始终提供；`statusline-setup`/`codeagent-guide` 仅非 SDK 入口；
  `verification` 由特性开关控制。只读内置在 `disallowed_tools` 里屏蔽 `Agent/Edit/Write/NotebookEdit` 等。
- **定义结构**：`AgentDefinition{ name, description, source, path(仅展示), system_prompt, config }`；
  `AgentConfig` 字段见 §3.7。
- **写入**：`create/update/remove` 只作用于 Project/User 目录；`register_provider` 供插件来源接入；派发不使用写接口。
- **HTTP**：宿主已提供 `/api/v1|v2/agent`、`/api/v2/agent/{id}/detail`、create/update/delete（定义管理，不是派发入口）。
- **错误**：`AgentCatalogError{NotFound,Invalid,Conflict,Unsupported,Unavailable}`；派发时 `NotFound → AgentTypeNotFound`，
  `Invalid/Unavailable → 内部/不可用错误`。

**派发时的使用规则**：

1. **mode 过滤**：只接受 `AgentMode::Subagent` 与 `All`；`Primary` 专属定义拒绝（`AgentModeNotSubagent`），
   不回退到通用代理。
2. **工具**：`tools` 是白名单（`None`=继承全部），`disallowed_tools` 是排除项 → 映射为
   `ToolPolicy{allow=config.tools, deny=config.disallowed_tools}`（deny 同时包含内置定义的排除项）。
3. **模型（四类取值 + effort，本轮定稿）**：
   - `inherit` → **不提交模型目标**（`AgentOptions.model = None`），不是去读父级模型。
   - `provider/model` → 按**第一个** `/` 拆成 provider + model；模型标识可再含 `/`
     （`openrouter/anthropic/claude` 合法），任一段为空报 `MissingField{ field: "model" }`。
   - 具体模型 ID（无 `/`）→ 运行期 `ModelRef { provider: String::new(), model }`；空串表示
     "未指定 provider"，Loop 转成 `ModelTargetOptions{ route: None, model_id: Some(..) }`，
     model-access 按作用域唯一性解析（0 或多匹配即 `InvalidConfig`）。
   - 角色别名 `smallModel`/`mainModel`/`deepModel`/`vlModel` → 定义层只产出
模型取值的解析在**定义层**完成（上游实现）：`resolve_model` 把 `inherit` / 角色别名 / `provider/model` 分类后，用 `ModelSelector::resolve_role_for_session` 按调用方会话解析成运行期模型；别名解析失败或选模服务缺席返回 `ModelAliasUnresolved`，不静默回退默认模型。裸模型名与缺失 provider 按 `MissingField` 显式拒绝（接入标识可选尚未落地）。


   - **时序**：`resolve_definition`（语法形状）→ `route_and_gate`（别名解析）→ `create_session`
     （子会话）→ `run_agent(AgentOptions.model)`。别名解析发生在派发层，协作方不再需要子会话
     已落库；解析用的是**调用方**会话作用域。
4. **effort** 映射为 `ModelRef.reasoning_effort`；**max_turns** 写进 `RunAgentRequest.limits`
   的 `max_turns`（见 §3.1.6.12），由 Runtime 的 Loop 在本次 Run 内执行。


5. **permission_mode**：`None` = 继承父会话；`Default` 是显式 default；映射到 `create_session.permission_mode`。
6. **initial_prompt** 只用于 `AgentMode::Primary` 的主会话，子代理忽略。
7. **系统提示**：`definition.system_prompt` 由派发层写入 `AgentOptions.system_prompt` 带下去；系统提示的组装归上下文插件（context-prompt）。当前生产装配优先使用 ContextService 快照，`AgentOptions.system_prompt` 需要上下文插件消费——这是上游接入项，不是本模块的阻塞。
8. **skills / mcp_servers / hooks** 已解析但执行侧未接入（技能预加载、MCP 就绪检查、hook 注册），列为 TODO。
9. **path** 是展示用字符串（已统一正斜杠），不能当文件路径使用；文件读写在 catalog 内部完成。
10. **派发工具名**：统一为 `Agent`（与内置只读定义的 `disallowed_tools` 一致）；本文其它处的“子代理/subagent”是概念，不是工具名。


#### 2.8 agent_runtime（智能体运行时，插件 ID：agent_runtime）

子代理执行层把“一次运行”委托给 `AgentRuntimeService`：Runtime 按会话维护 Agent 实例、输入队列与
Run 生命周期，并驱动 Loop 的三阶段（上下文装配 → 模型请求 → 工具执行）。子代理**不再自建运行循环**，
也不持有 `RunContext/RunResult` 之类的自造类型。

**依赖的接口方法**（`AgentRuntimeApi`，服务槽 `agent_runtime`）：

| 方法 | 入参 | 返回值 | 调用时机 | 说明 |
|------|------|--------|---------|------|
| `run_agent` | `RunAgentRequest { session_id, prompt, agent_options, limits }` | `Result<RunAgentReceipt, AgentError>`（含 `submission_id`、`instance_id`、`Started{run_id}`/`Queued{position}`） | 派发后、执行前 | 受理一次输入；排队输入在出队时才分配 `RunId`；`limits` 是本次 Run 的预算 |
| `wait_submission` | `session_id: &SessionId, submission_id: &SubmissionId` | `Result<SubmissionReport, AgentError>` | 同步子代理、恢复同步分支 | 等待终态；超时由调用方在 Future 外处理 |
| `status` | `session_id: &SessionId` | `Result<AgentSnapshot, AgentError>` | 查询进度 | 只含身份与忙闲状态（idle/busy/requires_action + loop_status），不含用量 |
| `list` | 无 | `Result<Vec<AgentSnapshot>, AgentError>` | 面板/诊断 | 列出全部已发布实例 |
| `abort` | `session_id: &SessionId` | `Result<AbortReceipt, AgentError>`（`Accepted/AlreadyInterrupting/NotRunning/StaleRun`） | 终止子代理 | 只中断活动 Run；排队输入不受影响 |
| `dispose` | `session_id: &SessionId` | `Result<(), AgentError>` | 子代理终态收尾 | 结算排队输入、移除实例；不卸载、不删除会话 |
| `shutdown` | `mode: ShutdownMode` | `Result<(), AgentError>` | 宿主代次退役 | 由 Runtime 自己在代次清理时调用，子代理不调用 |
| `lifecycle` | 无 | `RuntimeLifecycle`（`Open/Closing/Closed`） | 诊断 | 全局受理门禁状态 |

> **契约（C1，已落地）**：交互式语义由宿主发布的 `LaunchContextService` 给出，Agent Runtime 在创建实例时
> 读取并冻结到 `AgentContext`，同时在 `AgentSnapshot` 暴露；`status(session_id)` 可直接查询。详见 §5.7。

**关键约束**

1. **实例复用一致性**：同一 `session_id` 再次 `run_agent` 时，本次请求的**身份字段**必须与实例当前身份一致
   （`agent_id`、`parent_agent_id`、`agent_name`、`agent_type`、`source`、`extras`；由本插件注册的
   `agent-runtime/input-admission` 监听器比对），否则返回 `AgentOptionsConflict`。
   子代理复用“续命”时必须沿用首次派发的配置快照。`model`、`system_prompt`、`tool_policy` 属于运行期旋钮，
   由 Runtime 的默认合并规则刷新（下一个 Run 生效），不参与该比较。
2. **模型**：`AgentOptions.model = None` 表示“不提交模型目标，由模型服务按会话选择或部署默认解析”，
   不是继承父级；`"inherit"` 同样落到 `None`。定义里的裸标识按运行期 `ModelRef { provider: "" }`
   提交（空串 = 未指定 provider），`provider/model` 按**第一个** `/` 切分；角色别名由协同层派发前
   解析成具体模型（§2.7），Runtime 不再做别名解析。
3. **per-run 预算**：契约的 `RunAgentRequest.limits: LoopLimits` 按 Run 传入，未设置的项不设上限。
   子代理执行层把定义里的 `max_turns` 写进 `limits.max_turns`，由 Loop 的 `allow_turn` 执行；其余上限
   （`max_tokens`、`max_tool_calls`、`max_continuations`）由调用方按需声明（§3.1.6.12）。


4. **终止与清理**：`abort` 只影响活动 Run；`dispose` 才把排队输入结算为 `NotProcessed(Closing)`。
   Runtime 不自动回收实例，子代理终态后必须显式 `dispose(subagent_session_id)`。
5. **报告保留**：`outcome_retention`（默认 3600s）/`outcome_capacity`（默认 1024）之后报 `ReportExpired`；
   通知与结果读取要在保留期内完成。
6. **错误映射**：`AgentError` 变体（`NotFound/RuntimeClosed/InstanceLimit/QueueFull/AgentOptionsConflict/
   CreationTimeout/StaleInstance/ReportExpired/InstanceFaulted/...`）到 `AgentCoordinationError` 的映射见 §3.1.6.9。


