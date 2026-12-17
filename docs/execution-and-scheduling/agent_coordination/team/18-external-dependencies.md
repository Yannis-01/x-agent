# Agent协同 · Agent Team 设计：外部依赖（依赖总览与详细说明）

> 本文是 [Agent协同 · Agent Team（团队）设计](../team.md) 的一部分，包含原设计文档的第 3.1.6.11 节的「1. 依赖总览」与「2. 详细依赖说明」。各章内容原样保留，章节编号沿用拆分前的设计文档。

## 3.1.6.11 外部依赖

> **实现状态（2026-12-09）**：✅ 已落地。本模块消费的上游服务槽——`ToolRuntimeService`、`AgentRuntimeService`、
> 任务注册表 `TaskJobsService`（`codeagent.execution.task-jobs`，槽在契约仓 `task-jobs-contracts::services`，
> 插件内用 `TaskJobsRuntime` 适配；`inject` 里的**必需依赖**）、`SessionService`（继承型 fork 走它的 `SessionApi::fork_session`）、
> `SessionMetaService`、`ContextAttachmentsService`、`SessionPermissionModeSwitchService`/`SessionPermissionModeQueryService`、
> `ApprovalReplyPort`、`FeatureFlagSdk`、`SettingsProvider`、`ConfigSchemaRegistry`、`FileSystemService`、`StorageService`——
> 均已落地。`session-worktree` 已由 session-management 实现；团队派生成员时仍不建立工作副本，本插件**不依赖**它。旧的 `SessionForkService` 仍是 ⛔ 桩/未实现。
> 团队能力由本仓单 crate `agent_coordination` 承载（catalog `delivery: "mvp"`、`package: "codeagent-plugin-agent-coordination"`、
> 服务槽 `codeagent.agent.coordination`）；合并设计的两包形态（`agent-task` / `agent-collaboration`）是目标态，
> 本轮不采用，因此**没有** `ReservedPortContract`。

> **调用约定**：所有上游能力只经 Cordis 服务槽获取——`context.get::<S>()` 得 `ServiceRef<S>`，再用 `service.call(|s, _| ...)` 或 `service.call_async(|s, _| async { ... })` 调用。本 crate 不引入任何上游插件的 Rust 依赖，只依赖本仓契约 crate（`crates/core/contracts/agent-coordination-contracts`、`agent-runtime-contracts`、`core-contracts` 等）与 `cordis-plugin-sdk`；插件之间不得有生产依赖（`scripts/check_plugin_boundaries.py` 门禁）。

### 1. 依赖总览（服务槽总表）

| 依赖服务 | `Service::NAME` | 契约 crate | 用途 | 落地状态 |
|---|---|---|---|---|
| `ToolRuntimeService` | `codeagent.tool.runtime` | `tool-execution-contracts` | 注册团队工具（`TeamCreate`/`TeamDelete`/`SendMessage`）与 `Agent` 工具的 executor；成员每次工具调用走统一管线与权限前置 | ✅ 已落地 |
| `AgentRuntimeService` | `agent_runtime` | `agent-runtime-contracts` | 成员一轮工作：`run_agent` + `wait_submission`，以及 `status`/`list`/`abort`/`dispose`/`lifecycle` | ✅ 已落地 |
| 任务注册表 `TaskJobsService` | `codeagent.execution.task-jobs` | `task-jobs-contracts::services`（契约仓；插件 crate 只重导出） | 成员任务登记、进度、终态、终止；宿主侧适配器是插件内 `ports/task_jobs.rs::TaskJobsRuntime` | ✅ 已落地 |
| `SessionService`（含 `SessionApi::fork_session`） | `codeagent.context.session` | `context-management-contracts` | 成员会话创建/打开/关闭/删除、转录消息读写；继承型子代理的会话分叉也在这里 | ✅ 已落地 |
| `SessionMetaService` | `codeagent.context.session-meta` | `context-management-contracts` | 成员归属指针 KV（`plugin_name="codeagent.team"`、`name="membership"`） | ✅ 已落地 |
| `ContextAttachmentsService`（插件 `context_assembly`） | `context-attachments` | `context-management-contracts::context` | leader 每轮注入团队上下文/成员邮箱/存活状态，并排空消息箱 | ✅ 已落地（三个团队相关的提供方类型已存在；团队侧静态段与序列化服务在 `apply` 里登记） |
| `SessionPermissionModeSwitchService` / `SessionPermissionModeQueryService` | `codeagent.permission.session_mode` / `codeagent.permission.session_mode.query` | `permission-contracts` | 成员权限模式设置/查询/恢复/移除 | ✅ 已落地 |
| `PermissionApprovalService` | `permission_approval`（见 `permission-approval` 契约 `services/permission_approval/service.rs`） | `authorization-and-approval-contracts` + `permission-approval` 契约 | 把 `tool.execute.ask` 转成人可答复的审批请求 | ✅ 已落地（成员身份字段缺口见 §3.1.6.11-2.5） |
| `FeatureFlagSdk` | `codeagent.feature-flags` | `configuration-and-feature-flags-contracts` | 团队能力总开关（建议 key `team.enabled`） | ✅ 已落地 |
| `SettingsProvider` | `codeagent.settings.provider` | `configuration-and-feature-flags-contracts` | 读取强类型团队配置 | ✅ 已落地 |
| `ConfigSchemaRegistry` | `codeagent.settings.registry` | `configuration-and-feature-flags-contracts` | 注册 `teammateMode`/`teammateDefaultModel`/`cleanupPeriodDays` 强类型字段 | ✅ 已落地 |
| `FileStore`（插件 `fs`） | `codeagent.fs` | `fs-contracts` | 团队档案/消息箱原子写（临时文件 + fsync + rename） | ✅ 已落地 |
| `StorageService`（插件 `storage`） | `codeagent.storage` | `storage-contracts` | 消息箱 JSONL 追加与读取、团队目录内其它资产 | ✅ 已落地 |
| `Subagent` 模块（本 crate 内，属 Collaboration 插件） | —（不发布服务槽） | 本仓 `subagent` 子模块；对外方法以契约 crate 的 `Subagent`（8 方法）为准 | 成员派发的唯一入口 `dispatch(DispatchInput)` 与终止/恢复 | ✅ 同 crate 内模块 |
| Hook 事件 `SubagentStart` / `SubagentStop` / `TeammateIdle` | —（事件名，非服务槽） | `hook-management-contracts`（`SubagentStartHook`/`SubagentStopHook`/`TeammateIdleHook`） | 成员启停与"一轮工作结束转 idle"的外部钩子 | ✅ 已注册且插件已挂载（`TeammateIdle` 目前无生产者） |

**依赖方向**：本 crate → 契约 crate + `cordis-plugin-sdk`，单向；上游插件不反向依赖团队模块。表内"落地状态"只描述上游能力是否可用；团队侧的工具注册、附件注册、7 条 REST 与 13 类 `team.*` 事件发射**本轮均已落地**。

> **任务契约以合并设计为准**：任务能力由任务注册表 `TaskJobsService`（服务名 `codeagent.execution.task-jobs`，槽在契约仓 `task-jobs-contracts`）提供。`crates/core/plugins/execution-and-scheduling/background-jobs` 只是后台工作监督适配层（`FileMaintenanceService`/`CredentialJobsService`/`DesktopDeliveryService`/`WorkerSupervisionService`/`WasiHealthService`/`SchedulerService`），**不是**任务注册表，团队不得依赖它登记成员任务。

### 2. 详细依赖说明

#### 2.1 任务注册表：`TaskJobsService`（`codeagent.execution.task-jobs`）✅

**实现状态（2026-12-09）**：✅ 已落地。任务注册表的实现是 `crates/core/plugins/task-jobs`
（包 `codeagent-plugin-task-jobs`）；它的 Cordis 服务槽**在契约仓 `task-jobs-contracts::services`**
（`pub struct TaskJobsService(pub Arc<dyn TaskJobs>)`，`Service::NAME = "codeagent.execution.task-jobs"`，
`registry()` 取底层端口）。槽放在契约 crate 是边界门禁的要求：团队插件只允许依赖契约 crate，
不能 `use codeagent_plugin_task_jobs::…`。团队经**本仓领域端口** `TaskRuntimePort`
（`crates/core/contracts/agent-coordination-contracts/src/ports.rs`）消费任务能力，插件内的
`src/ports/task_jobs.rs::TaskJobsRuntime` 负责逐字段映射；团队**不**实现任务运行时，也**不**持有任务状态机。
`inject` 用 `.require::<TaskJobsService>()` 声明它与另外八个上游服务并列，属于**必需依赖**——服务缺席时
代次停在 `Pending`、不进入 `apply`。

**端口的真实形状（不是旧稿的 `TaskService` 方法集）**：

```rust
pub trait TaskRuntimePort: Send + Sync {
    fn is_available(&self) -> bool;
    fn register(&self, registration: TaskRegistration)
        -> Result<TaskRegistrationReceipt, TaskError>;
    fn progress(&self, handle: &TaskHandle, progress: TaskProgress)
        -> Result<TaskStatus, TaskError>;
    fn finish(&self, handle: &TaskHandle, result: TaskTerminalResult)
        -> Result<TaskStatus, TaskError>;
    fn stop(&self, task_id: &TaskId, origin: CancelOrigin) -> Result<TaskStatus, TaskError>;
}
```

**与旧稿的差异（订正项）**：

| 旧稿 | 本轮实现 |
|---|---|
| `register(ctx, reg, QuotaReservation)` | 端口无授权上下文、无 `QuotaReservation`；配额在登记簿 `start` 内一次性结算 |
| `mark_running(handle, RunningResources)` | **删除**：登记即 `Running` |
| `TaskSnapshot { attempt, revision, .. }` | **删除**：`progress`/`finish`/`stop` 直接返回 `TaskStatus`（`Running/Completed/Failed/Stopped`） |
| `finish -> TerminalReceipt` / `stop -> StopReceipt` | **删除**：`finish` 返回请求的终态；`stop` 返回 `Stopped` 或当前终态 |
| `promote_to_background`、`get`、`read_output`、`ExecutionHandle::*` | 端口不表达：团队的"成员一轮"只登记/进度/结算/终止；输出读取与前台转后台不在本层 |
| `TaskTerminalStatus::{Completed, Failed, Stopped}` | 只有 `Completed` / `Failed`；终止只经 `stop()` |
| `TaskRecord` / `TaskAttempt` 等数据模型 | 端口只暴露 `TaskRegistration` / `TaskRegistrationReceipt` / `TaskProgress` / `TaskTerminalResult` / `CancelOrigin` 等值类型；登记簿内部模型不外泄 |

**团队动作用例 → 端口调用映射**：

| 团队动作用例 | 调用 | 说明 |
|---|---|---|
| 成员派生（每轮受理） | `register(TaskRegistration { kind: LocalAgent, description: "<成员名> round", root_session_id / owner_session_id = leader 会话, parent_session_id = Some(leader 会话), tool_call: None, counts_as_subagent: false })` | `LifecycleLayer::spawn_member` 在 `run_agent` 受理之后登记**本轮**任务，把 `task_id` 写回名册成员行；`MemberInfo::task_id` 与名册 `task_id` 因此是最近一轮的编号。任务注册表是必需依赖，不存在“整套调用跳过”的装配形态 |
| 每轮工作进度 | **不调用** | 团队成员一轮 = 一次 `run_agent`；进度上报的粒度（轮内 Turn）本轮不接入，任务判活按活动观测 |
| 一轮工作终态 | `finish(handle, TaskTerminalResult { status, summary, usage })`（`status` 只有 `Completed` 与 `Failed`） | 在成员台账的结算 future 里执行（唯一结算方）：`Completed`/`Stopped` → `Completed`，`Failed`/`Interrupted`/未执行/等待出错 → `Failed`；完成摘要取回复正文、用量取运行报告 |
| 强制终止成员 | 持有 `task_id` 时 `stop(&task_id, CancelOrigin::Parent)` | 编号现在来自名册（派生时写回），终止链路因此真的会请求一次 `stop`；取消先于结算时结算 future 被丢弃，不会又 `finish` 成完成 |
| 崩溃恢复 | `Subagent::query_recovery_candidates(parent_session)` / `batch_recover(parent_session, agent_ids)`（同 crate 的 subagent 模块） | 恢复候选只从**进程内派发台账**里 `Failed` 且失败类型已知的记录算出，不来自父会话转录、也不来自任务表 |
| 并发/深度门控 | 子代理侧 `DispatchGate` + 成员台账 | 会话派发默认 10、深度默认 5；团队成员不计入子代理并发槽 |

**成员执行生命周期**：同进程成员把**多个工作轮次维持在同一个成员执行生命周期**中。成员执行生命周期（创建到退出）= 多个工作轮次；每个工作轮次 = 一次 `run_agent` + `wait_submission`。**任务按轮登记、按轮结算**：run settle 时本轮任务 `finish` 成 `Completed`/`Failed`，成员档案进入 `idle`；Task 有独立终态，一轮结束不反推成员退出。唤醒 = 同一会话再次 `run_agent`（`AgentOptions` 逐字段一致，新一轮登记新任务）；插话 = `run_agent(steer = Some(true))`。成员空闲处理顺序（合并设计 §2.3.3-4）：用户插话 → 整体终止 → 成员终止 → 退出请求 → 计划审批结论 → 未读来信（leader 优先，同优先级按顺序）→ 自主领任务 → 等待；**投递哪一条由团队侧选择，Runtime 队列是 FIFO、无优先级**。

**事件、输出与计数**：`task.started` 在登记成功后由注册表发布；`task.progress` 仅在上报时产生（团队成员本轮不上报进度）；`task.notification` 表示终态，对外发送 `completed`/`failed`/`stopped`。四类 `task.*` 事件已由 `bootstrap/src/service/startup.rs::task_event_mappings` 映射到 SSE。成员轮次在服务在位时登记任务，因此**会产生登记与终态事件**；`counts_as_subagent = false`，不计入直接父级活动数、不触发 `task.subagent_idle`。`task.subagent_idle` 只由子代理的父级活动计数归零发布（载荷另带 `parentSessionID`）。任务输出由登记簿在启动闭包里创建（位置随 `TaskRegistrationReceipt::output` 给出），团队**不**直接写输出文件。通知预算（每轮条数/字符）本轮未落地。

**清理由宿主承担**：父代理执行结束清理其命令与前台子代理；会话关闭撤销该会话派发；进程退役按类型移交或回收已登记资源。

**降级/边界**：

0. **登记失败（端口可用但 `register` 被拒）**：只记一条 WARN 并继续——`task_id` 按 `None` 处理，本轮
   仍由成员台账推进与结算；不伪造编号、不回退任何执行形态。团队没有"同步形态"可退，放弃监控只会
   让这一轮永远无人结算。
1. **服务槽缺席**：任务注册表是**必需依赖**，缺席时协同插件的代次停在 `Pending`、不进入 `apply`——
   不发布 `AgentCoordinationService` / `SubagentMetadataService`、不注册任何工具与 REST，成员轮次
   与子代理派发都不会发生；`DisabledTaskRuntime` 桩已删除，因此**不存在**“不登记任务、只走成员台账”的
   降级形态。服务在位时成员每一轮都登记真实任务，成员状态仍以 `AgentRuntimeService::status` 为唯一
   事实源，输出以会话转录为唯一可查通道。
2. **无 `task.*` 事件**：leader 侧任务面板与 `TaskOutput` 退化；`team.*` 事件不受影响（由团队自己发）。
3. **无并发计数**：主会话"子代理全空闲"判定改为轮询 `status()` 或订阅 `session.idle`/`session.completed`，**不得**伪造 `task.subagent_idle`。
4. **无恢复候选**：崩溃恢复退化为"会话恢复后按名册重建成员上下文"，不做任务级恢复。
5. **无配额门控**：并发/深度上限由子代理派发层自行计数（需要状态，放不下无状态 guard），超限直接拒绝派生。
6. **后台不可用时不改路径**：成员的"一轮"本来就不等待模型终态（`run_agent` 受理即返回），因此没有"同步/后台"二选一；`fork` 返回明确的不可用原因。
7. **禁止**：不得在团队侧维护第二份任务状态机；不得由团队直接写任务输出文件（单写者、`OutputRef` 由登记簿分配）；不得把宿主进程句柄当持久恢复信息；不得依赖 `background-jobs` 适配层登记成员任务。

#### 2.2 工具运行时：`ToolRuntimeService`（`codeagent.tool.runtime`）✅

**实现状态**：✅ 已落地（`tool-execution-contracts`）。

**依赖的对外方法**：

| 方法 | 入参 | 返回值 | 调用时机 | 说明 |
|---|---|---|---|---|
| `register`（`ToolCatalog`，**唯一注册入口**） | `scope: &ScopeKey`、`definition: ToolDefinition`、`options: ToolRegistrationOptions` | `ToolRegistration` | `apply` 阶段 | 注册四个工具；**执行体写在 `ToolDefinition.executor` 内**，不另注册执行绑定 |
| `unregister` | `registration: &ToolRegistration` | `bool` | `context.defer` 关闭时 | 注销；配合 `drain_registration` 排空在途调用 |
| `drain_registration` | `registration: &ToolRegistration` | `ToolRuntimeFuture<()>` | `context.defer` 关闭时 | 排空已受理的在途调用（**没有** `register_execution`/`ToolExecutionBinding`；`drain_execution` 只用于 around/delegate 绑定） |
| `schemas` | `scope` | 工具 schema 集 | 派生成员时裁剪工具面 | 为 `AgentOptions.tool_policy` 提供可用工具清单 |
| `lookup` | `scope: &ScopeKey`、`name: &ToolName` | `Option<ToolDefinition>` | 诊断、契约测试 | 只用于确认注册结果 |
| `prepare`（`ToolGateway`） | `call: ToolCall`、`ctx: ToolCallContext` | `ToolPreparedCall` | Loop 每次工具调用 | resolve → rewrite → schema → validate → mode |
| `execution_mode` | `prepared: &ToolPreparedCall` | `ToolExecutionMode` | `prepare` 之后、`invoke` 之前 | `Parallel` / `Exclusive`（缺省 `Exclusive`） |
| `invoke` | `prepared: ToolPreparedCall` | `ToolBodyOutput` | 调用方决定并发后 | before waterfall → ask watermark → guards → admit → execute → describe output → after waterfall |
| `reject` | 拒绝原因 | 收敛为拒绝结果 | `before`/`guard` 判定 `Deny` 时 | 把调用收敛为模型可见的拒绝输出 |
| `register_before` / `register_guard` / `register_after` / `register_ask` / `register_rewrite` | 处理器 | 注销句柄（随插件关闭回收） | `prepare` 阶段 | 团队**不**注册 `before`/`guard`（权限由 `permission` 插件承担）；仅在需要观测时注册 `after` |

**工具定义与绑定**：`ToolDefinition` **没有**权限字段——权限不由工具定义声明，而由 `tool.execute.before` waterfall（`permission` 插件注册）、`tool.execute.guard`（仅 Allow/Deny）与 `tool.execute.ask` waterfall（single-claim）承担。团队工具的 `executor` 只做参数校验与业务动作，`required_capabilities` 用于能力声明。执行器类型为 `ToolExecutor = Arc<dyn Fn(ToolExecution) -> ToolRuntimeFuture<'static, ToolBodyOutput> + Send + Sync>`。

**工具注册时序（真实方法名）**：

```mermaid
sequenceDiagram
    participant PL as 插件加载器
    participant ACS as ACS AgentCoordinationService
    participant TRT as TRT ToolRuntimeService
    participant TC as ToolCatalog

    Note over PL,ACS: prepare 阶段
    PL->>ACS: prepare(context)
    ACS->>ACS: 构造 ToolDefinition（TeamCreate / TeamDelete / SendMessage）
    ACS->>TRT: register(&ScopeKey, ToolDefinition, ToolRegistrationOptions)
    TRT->>TC: 写入作用域目录
    TC-->>TRT: ToolRegistration
    TRT-->>ACS: ToolRegistration
    Note over ACS: 句柄登记到 context.defer 清理列表
    ACS->>ACS: 四个 ToolDefinition 各自带 executor（无独立执行绑定）

    Note over TRT: 运行时（每次工具调用）
    TRT->>TRT: prepare(ToolCall, ToolCallContext)，产出 ToolPreparedCall
    TRT->>TRT: execution_mode(&ToolPreparedCall)
    TRT->>TRT: invoke(ToolPreparedCall)

    Note over PL,ACS: 关闭阶段（context.defer）
    PL->>ACS: 插件关闭
    ACS->>TRT: unregister(&ToolRegistration)
    TRT->>TC: drain_registration（排空在途调用）
    TRT-->>ACS: bool
```

**执行管线（`invoke` 内部）**：

```mermaid
flowchart LR
    A["prepare(ToolCall, ToolCallContext)"] --> B["ToolPreparedCall"]
    B --> C["execution_mode → Parallel / Exclusive"]
    C --> D["invoke(ToolPreparedCall)"]
    D --> E["tool.execute.before waterfall<br/>PreToolDecision::Allow / Deny / Ask"]
    E -- Deny --> R["reject → 模型可见拒绝输出"]
    E -- Ask --> F["tool.execute.ask single-claim<br/>AskResolution::Allow / Rejected / Cancelled / Unavailable"]
    E -- Allow --> G["tool.execute.guard<br/>ToolGuardDecision（仅 Allow / Deny）"]
    F -- Allow --> G
    F -- "Rejected / Unavailable / Cancelled" --> R
    G -- Deny --> R
    G -- Allow --> H["admit → execute → describe output"]
    H --> I["tool.execute.after waterfall"]
```

**协作关系**：`Agent` 工具的团队参数分流 → `Subagent::dispatch(input, caller)` → `create_session` + `run_agent`；团队工具（`TeamCreate`/`TeamDelete`/`SendMessage`）是团队服务的薄封装，不经团队内部 trait。

**降级/边界**：注册失败（`ScopeKey` 冲突、能力不足）→ `prepare` 直接失败，插件不得进入 `apply`；`drain_registration` 未排空时不得注销（在途调用会拿到已卸载定义）；`invoke` 的拒绝输出对模型可见，团队**不得**在 `executor` 内吞掉拒绝；`execution_mode` 缺省 `Exclusive`，团队不得假设并发。

#### 2.3 Agent 运行时：`AgentRuntimeService`（`agent_runtime`）✅

**实现状态**：✅ 已落地（`agent-runtime-contracts`）。

**依赖的对外方法**：

| 方法 | 入参 | 返回值 | 调用时机 | 说明 |
|---|---|---|---|---|
| `run_agent` | `req: RunAgentRequest` | `RunAgentReceipt` | 成员一轮工作开始 | 成员固定 `agent_type = "teammate"`、`source = "team"`、`extras` 带 `codeagent.team.*` 四键 |
| `wait_submission` | `session_id: SessionId`、`submission_id: SubmissionId` | `SubmissionReport` | 每轮工作结束 | 成员"一轮工作"的完成点；`AbortReceipt`/`SubmissionOutcome` 由此判定终态 |
| `status` | `&SessionId` | `AgentSnapshot` | 存活判定、界面状态 | 成员 `running`/`idle` 的唯一事实源 |
| `list` | — | 实例快照集 | 名册对账 | 对账"名册里有、运行时没有"的残留 |
| `abort` | `&SessionId` | `AbortReceipt` | 强制终止、判定失联 | 只中断活动 Run，排队输入不受影响 |
| `dispose` | `&SessionId` | — | 成员收敛 | 终态后必须显式调用；排队输入结算为 `NotProcessed(Closing)` |
| `lifecycle` | — | 生命周期句柄 | `prepare`/`apply` | 插件启停与排空 |

**协作关系**：团队不实现模型-工具循环。成员一次"干活"= `run_agent` + `wait_submission`；轮内工具调用走 `ToolRuntimeService` 管线，权限走 `permission` 插件；成员存活与阶段由 `status` 与 `agent-runtime/loop-stage` 事件推导（阶段化超时策略见 §3.1.6.9）。

**降级/边界**：

1. **实例复用**：同一 `session_id` 再次 `run_agent` 必须 `AgentOptions` 逐字段相等（含 `extras`、`source`），否则 `AgentError::AgentOptionsConflict`；改身份必须 `dispose` 重建。
2. **取消是 Run 级**：`abort` 只中断活动 Run，排队输入不受影响；**没有**"停当前轮保留 agent"的能力。
3. **实例不自动回收**：不 `dispose` 会占用 `RuntimeConfig.max_instances = 128` 名额。
4. **没有心跳/活动上报 API**，也没有"等下一次输入"接口；`wait_idle()` 只在插件具体类型 `AgentHandle` 上，不在契约里，其它插件拿不到。
5. **没有 per-run 预算注入**：`LoopLimits` 生产装配不设置（默认不限）；"继承型最多 200 轮"需按 `agent-runtime/loop-stage` 计数后 `abort`（弱约束）。
6. **结果保留期**：`outcome_retention = 3600s`、`outcome_capacity = 1024`，超期读取报 `AgentError::ReportExpired`。

#### 2.4 权限决策与模式：`permission` + `SessionPermissionModeSwitchService` / `SessionPermissionModeQueryService` ✅

**实现状态**：✅ 已落地（`permission` 插件 + `permission-contracts` + `context-management-contracts` 的 `PermissionMode`）。

**决策 4 层**（`permission` 插件；团队**不得**自建判定链）：

| 层 | 输入 | 输出 | 说明 |
|---|---|---|---|
| 1. 系统白名单 | 目标路径 | 放行 / 继续 | `SystemWhitelistEntry::TeamsDir` 已放行 `{config_home}/teams` |
| 2. 规则 | 工具名 + 入参 | `Allow{reasons}` / `Deny{reasons}` / 继续 | process / workspace / session 三级作用域，命中即短路 |
| 3. 权限模式 | 会话模式 | `Allow` / `Deny` / `Ask(AskDetails)` | 六档模式，见下表 |
| 4. 路径安全 | 路径 | `Allow` / `Deny` | 越界即拒绝 |

**权限模式六档与对 `Ask` 的处理**：

| 模式 | 模式 id 字符串 | 对 `Ask` 的处理 |
|---|---|---|
| `AcceptEdits` | `acceptEdits` | 工作目录内非只读操作放行，其余保持 `Ask` |
| `BypassPermissions` | `bypassPermissions` | 放行（受 `CODEAGENT_DISABLE_BYPASS_PERMISSIONS_MODE` 约束） |
| `Default` | `default` | 保持 `Ask`（回到人确认） |
| `DontAsk` | `dontAsk` | 拒绝 |
| `Plan` | `plan` | 只读操作放行、写操作拒绝 |
| `Auto` | `auto` | 走分类器 `AutoClassify::{Allow, Deny, Ask}` |

**依赖的对外方法**：

| 方法 | 入参 | 返回值 | 调用时机 | 说明 |
|---|---|---|---|---|
| `set_session_permission_mode` | `selection: ModeSelection` | `Result<()>` | leader 改成员模式（`PUT /team/{teamName}/members/modes`） | 按 `sessionId` 存，变更发 `permission.mode_changed`；批量变更先校验全部成员与 6 个模式，单档案版本原子提交 |
| `get_session_permission_mode` | `session_id` | `Option<PermissionMode>` | 成员派生、界面展示 | 未设置即回落全局默认 |
| `restore_session_permission_mode` | `session_id` | `Result<()>` | 会话恢复 | 从 session-meta 恢复 |
| `remove_session_permission_modes` | `session_id` | — | 成员销毁、团队解散 | 清 session-meta `(plugin_name="codeagent.permission", name="permission_mode")` |

**协作关系**：成员每次工具调用的权限结论来自 `tool.execute.before`（`PreToolDecision::Allow` / `Deny{reason}` / `Ask{reason}`）→ `tool.execute.guard`（仅 Allow/Deny）→ `tool.execute.ask`（single-claim，`AskResolution::Allow` / `Rejected{reason}` / `Cancelled` / `Unavailable`）。团队只在"成员身份 + 团队上下文"上做门控（嵌套深度、并发、模型选择），**不声明**权限规则。

**降级/边界**：

1. **调用者身份**：`TrustedCaller` 由 Loop 用 `(agent_context.agent_id, session_id)` 铸造（`agent_id()`/`session_id()`/`has_capability`）；`ToolAccessPolicy::new(caller, scope, allow, deny)` 的白/黑名单来自 `AgentOptions.tool_policy`——团队成员的工具面裁剪必须在派生时落进 `tool_policy`，运行期不可改。
2. **`guard` 不能 `Ask`**：需要人确认的只能走 `tool.execute.ask`。
3. **无人认领**：`AskResolution::Unavailable` → 按拒绝收敛（见 §3.1.6.11-2.5），不得视为放行。
4. **不改 leader 自身模式**：`mode_grant` 只切被审批会话的模式；"始终允许"只写规则。
5. **强制计划模式**：强制计划时只授予规划能力，批准与计划版本绑定，批准后按真实权限模式重新装配。
6. **沙箱相关事件**（`team.sandbox.permission.request`/`team.sandbox.permission.response`）已在事件契约 crate 声明，但**发射点与公开投影都不存在**：待上游沙箱拦截能力落地后，按"事实 → `TeamEventSink` → 插件公开投影"的同一两层接入（当前无实现，也未登记进事件目录）。

#### 2.5 审批代理：`PermissionApprovalService`（`permission_approval`）✅

**实现状态**：✅ 已落地（`authorization-and-approval-contracts` + `permission-approval` 契约 `services/permission_approval/service.rs`）；成员身份字段缺口 🟡。

**依赖的对外方法**：

| 方法 | 入参 | 返回值 | 调用时机 | 说明 |
|---|---|---|---|---|
| 提交 ask（`CreateAskRequest`） | `AskScope{subject, workspace, session}`、`AskCorrelation{category, operation_id, binding_digest}`、`AskPresentation{title, message, details}`、`timeout`、`always_plan` | `PermissionApproval` | `tool.execute.ask` 处理器内 | 把"需要人确认"的成员工具调用转成审批请求；请求经 leader 路由，用户可见成员名与颜色 |
| 查询（`AskRequestView`） | `request_id` | `AskRequestView` | 界面拉取、断线重放 | 与 `permission.asked` 事件同源 |
| 答复（`ReplyAsk`） | `request_id`、`command_id`、`choice`（`Once`/`Always`/`Reject`）、`message` | `Result<()>` | leader 审批后 | `POST /api/v{1,2}/permission/{requestID}/reply`；按请求 ID、发送者、目标与有效期匹配，首个有效答复生效 |

**状态机与事件**：`AskState::{Pending, Approved, Rejected, Cancelled, Expired}`；事件 `permission.asked` / `permission.replied`（另有 `permission.timeout`）；默认不过期，`max_timeout = 86400s`；**无应答 → 按拒绝**（`Pending → Unavailable → Deny`）。

**"始终允许"**：`AlwaysAuthorizationPlan{handler_id, plan_schema, parameters, authorization_summary}` + 效果处理器 `settings_rule_grant`（写 `LocalSettings/{tool}` 规则并热刷新）/ `mode_grant`（切会话模式）；`AlwaysEffectState::{NotRequested, Pending, Applied, NotApplied, OutcomeUnknown}`。团队**不得**自建"始终允许"存储。

**成员身份字段缺口（🟡）**：链路上字段已存在——`ToolExecuteAskAgent { id, name, color }`（`id` 约定 `workerName@teamName`）→ `PendingPermission.agent_id`/`agent_name`/`agent_color` → `PermissionAskedProperties.agent_id`/`agent_name`/`agent_color`；但 `handle_tool_execute_ask` 的 `tool_request()` 当前**写死** `agent: None`，需由 ask 发起侧用 `TrustedCaller.agent_id` 解析填充。因此团队必须在提出 ask 时自行由团队档案补齐成员名与识别色，否则 leader 审批界面拿不到"谁在申请"。这是当前唯一需要团队补偿的审批链缺口。

**协作关系**：成员侧 `tool.execute.ask` → `CreateAskRequest` → `permission.asked`（SSE）→ leader 审批 → `ReplyAsk` → `permission.replied` → `AskResolution` 回到 `invoke`；审批结论同时留审计（§3.1.6.7）。单次允许、持久同类规则、拒绝、无答复各自记录审计，后两类向成员返回拒绝，取消后作废。

**降级/边界**：

1. 审批链不可用（无订阅方、无 `EventMapping`）→ `Ask` 一律收敛为 `Unavailable` → 拒绝；**不得**降级为自动放行。后台无直接交互弹窗：走自动决策，无决定即拒绝。
2. 团队自有事件（13 类 `team.*`）**声明齐全、5 类已发射**：事件声明在
   `agent-coordination-contracts::team::events`，唯一发射出口是插件内的 `TeamEventSink`，公开投影在
   插件自己的 `src/plugin/public_events.rs`（登记时自动写事件目录）。其余 8 类缺事实来源，未发射、
   未登记，逐类条件见 [SSE 事件设计](13-events-and-sse.md#33-落地清单当前实现)。
3. `binding_digest` 必须随 `AskCorrelation` 携带，避免"答复串到另一次调用"。
4. 超时由 `timeout` 控制，最长 `max_timeout = 86400s`；超时等价于拒绝，界面必须能收到 `Expired`。
5. 批准绑定会话、执行代次、工具、参数摘要、权限与有效期；历史批准只有成为显式持久规则时才影响之后的调用。

#### 2.6 上下文附件：`ContextAttachmentsService`（`context-attachments`）✅

**实现状态**：✅ 已落地（`context-management-contracts::context`）；三个团队相关的提供方类型常量已存在，团队侧静态 section 与序列化服务均在 `apply` 中登记（`team/attachments/team_context.rs`），两个动态 Mapper 在 `team/attachments/{mailbox,heartbeat}.rs`。

**依赖的对外方法**：

| 方法 | 入参 | 返回值 | 调用时机 | 说明 |
|---|---|---|---|---|
| `register_static_section` | `name: &str`、`provider: Arc<StaticAttachmentProvider>` | 注销句柄 | `prepare` 阶段 | 每次请求按当前 `AttachmentContext` 求值、不落转录、有 token 预算；承载 `TeamContext` 与 `TeammateHeartbeatStatus` |
| `unregister_static_section` | `handle` | — | `context.defer` 关闭时 | 注销静态 section |
| `register_attachment_serialize_service` | `subtype: &str`、`service: Box<dyn AttachmentSerializeService>` | — | `prepare` 阶段 | 未登记的附件不进入模型请求 |
| `static_attachments` | `&AttachmentContext` | 附件集 | 诊断、契约测试 | 只读求值 |
| `serialize_attachment` | 会话标识、`&AttachmentMessage` | `Result<AdapterMessage, SessionError>` | 组装请求、需要把附件发给模型时 | 走已登记的序列化服务，结果按会话和消息缓存；没有登记序列化服务时返回 `Err` |

**注入面与累加语义**：`AttachmentsCollectEvent`，`Event::NAME = "context/attachments"`，**累加式 waterfall**——订阅方以 Mapper 收到 `AttachmentsCollectPayload`，把附件追加到 `payload.attachments` 后返回，终端返回最终列表；`CollectType::{SessionCreate, SessionRestore, TurnStart, TurnEnd}`。团队用 Mapper 做**有副作用的排空**（读成员消息箱并标记已读），用静态 section 做**无副作用求值**。

**团队相关的提供方类型**：`team_context`（团队名册/角色）、`teammate_mailbox`（待处理消息）、`teammate_heartbeat_status`（阶段化存活状态）。**没有** shutdown_batch 类型——"关闭请求批量"若要作为独立附件，需先在契约里追加提供方类型常量（契约追加，待落地）。

**边界**：`AttachmentContext { session_id, collect_type, messages, context_window, model }`——处理器只拿到会话，**拿不到 agent_id**，成员身份必须由 session-meta 指针（`codeagent.team`/`membership`）或团队档案反查。

**降级/边界**：静态 section 求值失败不得让整轮组装失败（记日志 + 返回空附件）；Mapper 排空失败时**不得**标记已读（消息保留，宁可重复投递）；未注册序列化服务的类型不能写转录；`Steer` 输入的注入点固定在下一轮 `TurnStart`，团队不得在别处补注入。

#### 2.7 会话：`SessionService`（`codeagent.context.session`）✅

**实现状态**：✅ 已落地（`context-management-contracts`）。

**依赖的对外方法**：

| 方法 | 入参 | 返回值 | 调用时机 | 说明 |
|---|---|---|---|---|
| `create_session` | `params: CreateSessionParams` | `SessionHandle` | 派生成员时 | 成员 `session_id = member_agent_id`（必须 UUID 形状）、`parent_session_id = leader_session`、`permission_mode` 取当前模式 |
| `open_session` | `session_id` | `SessionHandle` | 唤醒、恢复 | 已存在返回 `SessionError::AlreadyExists` |
| `close_session` | `session_id` | — | 成员收敛 | 关闭后转录仍可查；同时撤销该会话派发 |
| `delete_session` | `session_id` | — | 团队解散、成员移除 | 不可恢复；删除前必须先收敛任务与名册 |
| `get_session_messages` | `session_id`、分页 | 消息集 | 成员输出回看 | 与转录文件同源 |
| `append_message` | `session_id`、`message` | — | 消息箱投递需要落转录时 | 自定义字段只能经 `Message.meta` |
| `list_sessions` | 过滤条件 | 会话集 | 名册对账 | **不能**替代子会话枚举：成员关系只从团队档案与 session-meta 指针推导 |
| `get_session` | `session_id` | 会话快照 | 存在性判定 | — |

**协作关系**：`Subagent::dispatch(input, caller)` → `create_session(session_id = member_agent_id, parent_session_id = leader_session)` → `run_agent`；成员身份落在 `AgentOptions`（`extras` 四键），会话只是承载。

**降级/边界**：

1. **转录布局固定**：`{config_home}/projects/{sanitize(cwd)}/{session_id}.jsonl`，会话目录 `{project_dir}/{session_id}/`，子代理转录 `{session_dir}/subagents/agent-{agent_id}.jsonl`——团队**不得**自建转录文件或改布局。
2. **`EntryInput` 是封闭枚举**（无自定义类型），不能追加任意记录；团队自定义元数据只能走 `Message.meta`（扁平化到条目顶层）。
3. **成员会话 ID 用成员 `agent_id`**，因此"成员身份"与"会话身份"一一对应；改身份必须新建会话。
4. `delete_session` 前必须先收敛任务与名册，避免"会话没了但任务还在跑"。

#### 2.8 会话元数据：`SessionMetaService`（`codeagent.context.session-meta`）✅

**实现状态**：✅ 已落地（`context-management-contracts`）。

**依赖的对外方法**：

| 方法 | 入参 | 返回值 | 调用时机 | 说明 |
|---|---|---|---|---|
| `set_session_meta` | `params: SetSessionMetaParams` | — | 成员派生、归属变更 | 值 `{ team_id, team_name, member_id, member_name, color, role }`；写入产生 `MetadataChanged` 事实；**写要求会话 Active**（否则 `MetaError::NotActive`） |
| `get_session_meta` | `session`、`plugin_name`、`name` | `Option<MetaValue>` | 成员身份反查（附件处理器拿不到 agent_id 时） | 本模块固定 `plugin_name = "codeagent.team"`、`name = "membership"` |
| `get_session_metas` | `session`、`plugin_name` | 键值映射 | 名册重建 | 一次取全量键 |
| `delete_session_meta_key` | `session`、`plugin_name`、`name` | — | 成员移除 | 只删一个键 |
| `delete_session_meta` | `session`、`plugin_name` | — | 团队解散 | 整插件命名空间清理 |

**协作关系**：session-meta 是**唯一跨进程可读的成员归属事实**（随会话转录恢复）；团队档案是团队级事实源，两者必须能互相校验，不得只用内存缓存。

**降级/边界**：`MetaError::NotActive` → 会话已关闭，团队只能"记录待补写"并在下次 `open_session` 后重试；写入失败不得回滚已在内存里生效的身份（但要记日志并告警）；成员身份缺失但持有团队上下文者的兼容口径见 §3.1.6.8。

#### 2.9 会话派生：`SessionService` 的 `SessionApi::fork_session`（不是旧的 `SessionForkService`）

**实现状态（2026-12-09）**：✅ 已落地。继承型子代理经 `SessionService` 的
`SessionApi::fork_session(&SessionId, ForkOptions) -> Result<ForkOutcome, ForkError>` 分叉；
`session-management` 提供真实实现（`codeagent/session/fork.rs::fork_session_inner`）。
旧的 `SessionForkService`（`codeagent.context.session-fork`）仍以轻量端口存在，但**本插件不解析、
不依赖**它。

| 方法 | 入参 | 返回值 | 调用时机 | 说明 |
|---|---|---|---|---|
| `api.fork_session` | `&SessionId`、`ForkOptions { mode, agent_id, at_anchor, custom_title, full }` | `ForkOutcome { session_id, mode, path, parent_session_id, copied_records }` | 继承型子代理派发前 | 实参固定 `mode: Clone`、其余 `None`（在最新消息处分叉、只复制最后一个压缩边界之后的上下文）；`agent_id` 刻意留空——传 `Some` 会让转录落到源会话的 `subagents/` 下，不再是可被会话服务直接驱动的会话 |
| — | — | `ForkError::{Unsupported, SessionNotFound, AnchorNotFound, Persistence, ..}` | 失败路径 | `Unsupported` → `BackgroundUnavailable`（能力缺口）；`Persistence` → `Internal`（真实故障，能力在场）；其余走 `crate::error::fork_error` |

**边界**：`ForkOutcome.parent_session_id` 必须等于请求的父会话，否则按实现违约报 `Internal`
（不采信这次分叉）。分叉不可撤销：之后任何失败（登记被拒、运行提交失败）都留下孤儿会话，
本层只报错、不回滚。"继承型最多 200 轮"没有实现载体（`RunAgentRequest` 没有 `loop_limits`，
见 §3.1.6.11-2.3）。

#### 2.10 特性开关与配置：`FeatureFlagSdk` / `SettingsProvider` / `ConfigSchemaRegistry` ✅

**实现状态**：✅ 已落地（`configuration-and-feature-flags-contracts`）。

**依赖的对外方法**：

| 方法 | 入参 | 返回值 | 调用时机 | 说明 |
|---|---|---|---|---|
| `FeatureFlagSdk::is_on` | `key: &str` | `bool` | `prepare`、每次派生 | 团队能力总开关（建议 key `team.enabled`，key 名待落地确认） |
| `FeatureFlagSdk::get_feature_value` | `key`、`default` | 值 | 需要灰度参数时 | 不做隐式类型转换 |
| `FeatureFlagSdk::eval_feature` | `key` | 求值结果（带原因） | 诊断 | 只读 |
| `FeatureFlagSdk::subscribe` | 处理器 | 订阅句柄 | `prepare` | 开关热切换：关闭时**不**销毁既有成员，只拒绝新建 |
| `SettingsProvider::bind_workspace` | `WorkspaceBinding` | 绑定句柄 | `prepare` | 绑定后才能读配置 |
| `SettingsProvider::read_config` | `&BoundWorkspace`、`Option<ConfigSource>` | 强类型配置 | 启动时快照 | 会话启动时快照捕获，运行期改动不影响本会话 |
| `ConfigSchemaRegistry::register_fields` | `Registration` | — | `prepare` | 注册强类型字段（**不是**任意 key/value） |

**强类型字段**：

| 字段 | 类型/取值 | 默认值 | 说明 |
|---|---|---|---|
| `teammateMode` | `auto` / `tmux` / `in-process` / `iterm2` | `auto` | 取值解析、探测与决策、显式拒绝已落地（S1，见[分屏成员后端](20-split-pane-backend.md)）；成员宿主与端到端执行 ⛔ 未落地（S2/S3），装配当前按 `host_configured = false` 把 `auto` 解析成进程内 |
| `teammateDefaultModel` | 三态：具体模型 / `inherit`(null) / 未配置 | 未配置 | 未配置回落硬编码默认模型；`inherit` 跟随 leader 模型 |
| `cleanupPeriodDays` | 非负整数 | 30 | `0` 表示禁用会话持久化 |

**环境变量兼容清单**：

| 变量 | 语义 | 状态 |
|---|---|---|
| `CODEAGENT_CLEANUP_ORPHANED_TEAMS_DAYS` | 孤儿团队保留期（天，默认 7；仅接受正数） | 保留为兼容契约，**当前未读取**：扫描器已接线（装配期 `sweep_all`），保留期仍取装配常量 7 天 |
| `CODEAGENT_CLEANUP_ORPHANED_TEAMS_DISABLED` | 孤儿清理总开关（禁用值 `1`） | 保留为兼容契约，**当前未读取**（禁用开关未实现；扫描随装配执行） |
| `CODEAGENT_DISABLE_BYPASS_PERMISSIONS_MODE` | 禁用 `bypassPermissions` 模式 | 由 `permission` 插件读取，团队只透传模式选择，不自行判定 |
| `CODEAGENT_MAX_NESTED_AGENT_DEPTH` | 派生深度上限（默认 5） | 由 Task/Subagent 侧读取，团队只透传配额 |
| `CODEAGENT_MAX_RUNNING_SUBAGENTS_PER_SESSION` | 单会话派发上限（默认 10） | 同上；团队不得自建第二份计数 |
| `CODEAGENT3_DISABLE_BACKGROUND_TASKS` / `CODEAGENT3_AUTO_BACKGROUND_TASKS` | 后台总开关 / 自动转后台（约 120 秒） | 由 Task 侧读取；关闭时团队成员一律同步派发 |

**降级/边界**：`FeatureFlagSdk` 不可用或 `team.enabled` 未定义 → 团队能力**默认开启**（只有显式 `false` 才关闭），另记一条 WARN；`read_config` 缺字段 → 用上表默认值，**不**报错；`register_fields` 与 `read_config` 必须成对（注册了才读得到强类型值），团队不得绕过 schema 读任意键；配额类配置取有效正整数，非法值回退默认并记一次告警。

#### 2.11 文件与对象存储：`FileStore`（`codeagent.fs`）/ `StorageService`（`codeagent.storage`）✅

**实现状态**：✅ 已落地（`fs-contracts` + `storage-contracts`）。

**依赖的对外方法**：

| 方法 | 入参 | 返回值 | 调用时机 | 说明 |
|---|---|---|---|---|
| `FileStore::write_text` | `target`、`content`、`intent: FsWriteIntent`、`signal` | `FsWriteOutcome` | 团队档案 `team.json` 写 | `FsWriteIntent::ReplaceIfVersion` 内部即"临时文件 + fsync + rename"；建队首写用 `CreateIfAbsent` |
| `FileStore::read_text` | `target`、`signal` | 内容 + 版本 | 读团队档案 | "读取失败"与"无此团队"必须区分 |
| `FileStore::stat` / `resolve` | 路径 | 元数据 / 规范路径 | 存在性判定、路径归一 | 规范路径用 `resolve`，不自行拼接 |
| `StorageService::append_jsonl` | `path`、`record` | — | 成员消息箱追加 | 单写者文件，追加即原子 |
| `StorageService::read_jsonl` / `flush_jsonl` / `close_jsonl` | `path`、分页 | 记录 / — | 读消息箱、落盘、收尾 | 按需 flush，不每条 fsync |
| `StorageService::save_file` / `read_file` / `delete_file` / `file_exists` | 路径 | — | 团队目录内其它资产 | — |
| `StorageService::open_database` | 路径 | 句柄 | **不用于团队** | 团队数据是 JSON/JSONL，不用数据库 |

**文件布局与"为什么不需要文件锁"**：

- **团队档案** `{config_home}/teams/<teamName>/team.json`：每团队一个文件、**单写者**（只有团队服务写），写走 `ReplaceIfVersion` 原子替换；并发写由版本 CAS 拒绝，而非加锁。临时文件与目标同目录、刷盘、校验版本后原子替换；读失败或档案损坏时保留原件。档案含 `team_id`、`revision`、`leader_id` 与成员表（成员含 `member_id`/`member_agent_id`）。
- **成员消息箱** `{config_home}/teams/<teamName>/mailbox/<recipient>/<sender>.jsonl`：**每 (发送者, 收件人) 一个文件、单写者**——一个成员只写自己的发出文件，任何文件都不存在两个写者；读方按目录扫描 + 每文件只读尾部，消息含 `seq`/`message_id`/`request_id?`/`expires_at?`；已读状态在收件人游标（session-meta `(codeagent.team, mailbox_cursor)` 或 `<recipient>/_cursor.json`），不在消息记录里。
- **心跳不落文件**：本期成员是同进程的，心跳由 `MemberSupervisor`/`TeamBackend` 以**内存阶段记录**维护，数据来源是 `AgentRuntimeService::status()`、`agent-runtime/loop-stage` 与 `session.*` 事件；`15 秒` 更新心跳与迭代进度，失联阈值生成/查询/工具/空闲/退出 = 60/300/600/60/30 秒，超阈值后再给 30 秒缓冲，收到新响应或有进展即取消处置，计时用单调时钟。因此**不存在**"跨进程只能靠共享文件判活"的前提（口径见 §3.1.6.9），**不需要**文件锁，也**不得**引入锁文件或锁机制。
- 结论：单写者 + 原子替换 + 版本 CAS 已覆盖竞态；分屏成员（⛔ 后置）届时才引入"每成员一个租约文件、单写者、原子替换、含 `seq`/TTL/`pid`"，leader 只读。

**降级/边界**：版本冲突 → 重读 + 重放本次变更（有限次），冲突持续则报错给调用方，**不得**覆盖写；读失败（IO/解析）→ 报错并保留原文件，损坏记录不得被"修复"覆盖；团队目录已在 `permission` 插件的系统白名单（`SystemWhitelistEntry::TeamsDir`）内放行，团队**不得**自行扩白名单；`write_text` 的 `signal` 必须透传，便于插件关闭时取消写。

#### 2.12 本 crate 内 `Subagent` 模块（不发布服务槽）✅

**实现状态**：✅ 同 crate 内模块（`subagent` 子模块，归属 Collaboration 插件），不对外发布服务槽。

| 方法 | 入参 | 返回值 | 调用时机 | 说明 |
|---|---|---|---|---|
| `dispatch` | `input: DispatchInput`（带团队参数时含 `team_name`/`member_name`/`color`/`role`） | 派发结果 | `Agent` 工具 executor 内部分流 | 团队参数存在即走团队成员路径：`create_session` + `run_agent` |
| `terminate` | 子代理标识、原因 | — | 成员强制终止 | 团队先 `stop(task_id, cancel_origin)` 再 `terminate`，最后清名册 |
| `resume_stopped` | 子代理标识 | — | 恢复 | 恢复续跑（`open_session` + 并发占位）；成员不使用（团队成员按轮次推进，不续命） |
| 查询类方法 | 子代理标识 | 快照 | 名册对账 | 只读 |

**协作关系**：`Agent` 工具（`ToolDefinition(name="Agent")`，执行体在定义内，由 subagent 子模块注册）是**唯一**的成员派生入口；团队不另建派生工具，也不得重复注册同名工具。团队/子代理的对外方法名以合并设计 §2.6 为准：`AgentTeam::{create_team, disband_team, create_member, send_message, shutdown_member, terminate_member, list_teams, set_member_modes, get_member_detail, resolve_identity, restore_team_context, cleanup_orphan_teams, check_heartbeat}`，`Subagent::{dispatch, terminate, resume_stopped, query_recovery_candidates, batch_recover, get_subagent_result, wait_subagents, list_subagents}`；本模块只在 `dispatch` 内部分流。

**降级/边界**：`dispatch` 是同步受理、异步执行——受理成功不等于成员开始工作，团队必须结合 `run_agent` 的受理回执（`RunAgentReceipt.disposition`）与 `wait_submission` 才能对外报"running"；团队成员**不得**再派生成员（花名册扁平约束）。

#### 2.13 Hook 事件：`SubagentStart` / `SubagentStop` / `TeammateIdle` ✅

**实现状态**：✅ 契约已注册（`hook-management-contracts` 的 `SubagentStartHook`/`SubagentStopHook`/`TeammateIdleHook`）、`hook-management` 插件已挂载；`TeammateIdle` **目前无生产者**，需团队补。

| 钩子 | 契约类型 | 团队 emit 时机 | 说明 |
|---|---|---|---|
| `SubagentStart` | `SubagentStartHook` | 成员 `run_agent` 受理后 | 只对"一轮工作开始"发一次；排队输入重放不重复发 |
| `SubagentStop` | `SubagentStopHook` | 成员 Run 终态（`finish` 之前） | 与任务终态一一对应，保证外部看到"任务终结即成员停止" |
| `TeammateIdle` | `TeammateIdleHook` | 一轮工作结束转 idle 时 | 当前无生产者，属待落地；补齐前外部只能靠 `team.member.status.changed`（`LifecycleLayer::finish` 已发 `idle`、`spawn_member` 发 `running`、`ShutdownCoordinator::request_shutdown` 发 `shutdown_requested`） |

**降级/边界**：hook 处理器失败只记日志，不阻塞成员流程；hook 事件**不得**携带提示词、模型响应、工具参数与输出、本机绝对路径（§3.1.6.7 日志约束）；`TeammateIdle` 不得依赖 `task.subagent_idle` 作为替代（空闲语义归任务注册表，插件不自行发射 `task.*`）。

#### 2.14 工作副本：`session-worktree`（会话级已实现，团队派生未接入）

**实现状态**：会话级的 `session-worktree` 已实现（`codeagent.context.session-worktree`）；但**团队派生成员时仍不建立**副本，成员 `CreateSessionParams.cwd` 与 leader 相同（或取 `additional_directories`），因此成员**没有**隔离工作副本。

**边界**：并发写同一工作区的冲突由 leader 侧约定规避（同一文件不并行派发；需要隔离时改用普通子代理并请求 `isolation: worktree`，或在会话里 `EnterWorktree`）。团队**不得**在文档或代码中假设"成员有独立工作副本"；成员工作副本属后置项。
