# Agent协同 · 子代理设计：外部依赖（依赖总览与详细说明）

> 本文是 [Agent协同 · 子代理（Subagent）设计](../subagent.md) 的一部分，包含原设计文档的第 3.1.6.11 节的「1. 依赖总览」与「2. 详细依赖说明」。各章内容原样保留，章节编号沿用拆分前的设计文档。

## 3.1.6.11 外部依赖

### 1. 依赖总览

子代理子模块依赖以下外部插件/trait（均通过依赖注入，不反向依赖宿主/内核）：

| 依赖模块 | 类型 | 用途 |
|---------|------|------|
| ToolRuntimeService（插件 ID：tool_runtime） | 上游服务 | 工具注册（`ToolCatalog`）与执行（`ToolGateway`）、guard/审批绑定 |
| SessionService（插件 ID：session_management） | 上游服务 | `create_session/open_session/close_session/delete_session/get_session_messages` |
| SessionForkService（插件 ID：session-fork） | 上游服务 | `fork_session`（继承型子代理）、`list_children` |
| AgentRuntimeService（插件 ID：agent_runtime） | 上游服务 | `run_agent/wait_submission/status/list/abort/dispose`；`status` 读取 `interactive`（契约已落地，§5.7） |
| TaskRuntimePort（本仓契约 crate `ports.rs`） | 上游 trait | `is_available` / `register` / `mark_running` / `output_ref` / `progress` / `finish` / `stop`；provider 是 Task 插件（未落地） |
| 事件发布（Cordis `ctx.emit` + bootstrap `EventMapping`） | 上游机制 | task.* 由后台任务插件发布；宿主补 `EventMapping`，见 §2.3 |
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

#### 2.1.1 任务运行时：Task 服务（已合入设计，实现待落地）

**状态**：任务运行时的权威契约已合入《详细设计-内核-执行与调度-Agent协同与Task插件》
（§2.3.1 Task 生命周期、§2.5 数据模型、§2.6 接口）。部署上是 Task 插件（`agent-task`，服务
`codeagent.execution.task`）与 Collaboration 插件（`agent-collaboration`）两个包；两者当前均未落地。
本仓 `crates/core/plugins/execution-and-scheduling/background-jobs` 只是后台工作监督适配层
（`FileMaintenanceService`/`CredentialJobsService`/`DesktopDeliveryService`/`WorkerSupervisionService`/
`WasiHealthService`/`SchedulerService`），**不含任务登记表**。因此本模块按"端口先接、能力后置"处理。

**子代理侧端口（对 `TaskService` 的子集声明，已交付；见 `crates/core/contracts/agent-coordination-contracts/src/ports.rs`）**：

```rust
/// 子代理与团队只依赖这几个入口；provider 是 Task 插件的 TaskService。
/// 端口是**同步**的：只做台账写入与状态推进，不做执行等待，因此不用 BoxFuture。
pub trait TaskRuntimePort: Send + Sync {
    /// 是否可用；不可用时后台请求降级、fork 拒绝（能力探测，只读）。
    fn is_available(&self) -> bool;
    /// 登记一次任务并占用配额（事务登记 TaskRecord/TaskAttempt/outbox，发 task.started）。
    fn register(&self, registration: TaskRegistration) -> Result<TaskHandle, TaskError>;
    /// 任务真正开始执行时置 Running。
    fn mark_running(&self, handle: &TaskHandle) -> Result<TaskSnapshot, TaskError>;
    /// 该任务尝试的输出引用（后台子代理写进 BackgroundResult.output_path）。
    fn output_ref(&self, handle: &TaskHandle) -> Result<OutputRef, TaskError>;
    /// 每轮工具调用后上报进度 → task.progress。
    fn progress(&self, handle: &TaskHandle, progress: TaskProgress) -> Result<TaskSnapshot, TaskError>;
    /// 终态收敛：固定终态、摘要与用量，结算配额。
    fn finish(&self, handle: &TaskHandle, result: TaskTerminalResult) -> Result<TaskSnapshot, TaskError>;
    /// 请求终止任务（按 CancelOrigin 区分来源）。
    fn stop(&self, task_id: &TaskId, origin: CancelOrigin) -> Result<TaskSnapshot, TaskError>;
}
```

> **与设计原稿的差异**：原稿的 `register`/`stop` 带 `AuthorizedContext`，`register` 还带
> `Option<QuotaReservation>`，`finish` 返回 `TerminalReceipt`、`stop` 返回 `StopReceipt`，且**没有**
> `output_ref`。实际端口不带授权上下文（归属由调用方在插件内校验）、配额在 `register` 内部结算
> （`QuotaReservation` 只作为类型保留），推进与结算统一返回 `TaskSnapshot`。
> 实现方当前是 `DisabledTaskRuntime`：`is_available() == false`，其余方法返回 `TaskError::Unavailable`。

**字段与语义**（权威定义在合并设计 §2.5）：

- `TaskRecord { task_id, kind, root_session_id, owner_session_id, parent_session_id, branch_id,
  latest_attempt, description, created_at, retention_policy }`；子代理/队友 `kind = local_agent`。
- `TaskAttempt { status, revision, mode, quota_held, counted_background, lease_owner/epoch,
  cancel_origin, terminal_reason, output_ref, usage, notified_at, 起止时间 }`；
  `status ∈ {Pending, Running, Completed, Failed, Stopped}`（`Stalled` 仅后台化工具）。
- `OutputRef`：内部受控输出引用；对外经适配器投影为 `output_file`。
- 事件 `task.started|progress|notification|subagent_idle` 双路路由 `session_id` + `parent_session_id`；
  并发计数归零由 Task 补发 `task.subagent_idle`。

**当前 provider**：`DisabledTaskRuntime`（`is_available() == false`，其余方法返回
`TaskError::Unavailable`）。

**接线规则（现在就按此实现）**：

| 场景 | 行为 |
|------|------|
| 同步子代理 | 不受影响：`create_session → run_agent → wait_submission` |
| 后台子代理（`run_mode=background`） | `is_available()==false` → **降级同步**（`wait_submission`，`SyncResult{actual_form: Sync}`），不登记任务、不发 `task.*`；可用时 `register` + `mark_running` 后立即返回 `BackgroundResult{task_id, output_path, ..}` |
| 继承型 fork | 不可用 → **拒绝启动**（`AgentCoordinationError::BackgroundUnavailable`），且在 `fork_session` **之前**拒绝，避免产生孤儿会话 |
| 异步恢复（run_agent 后不等待） | 依赖任务运行时 → 一并后置；同步恢复不受影响 |

**输出位置口径（C7 修订）**：权威输出是**子会话转录**；Task 的 `OutputRef` 只作面板与 `TaskOutput` 的
引用入口，子代理不把转录字节 `append` 进任务输出。`BackgroundResult.output_path`（任务输出）与
`SubagentResult.output_path`（子会话转录）是两回事，wire 的 `outputFile` 处要标注。

**TODO（Task 服务落地时）**：

1. 把 `DisabledTaskRuntime` 换成真实 provider，并把上表换成真实方法签名；
2. 接 `TaskEventPublisher`（§2.3）与 bootstrap 的 `EventMapping`；
3. 通知去重/预算按 `finish` 的 CAS 与事件投影标记落地；
4. 异步恢复与父会话通知落盘。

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

#### 2.3 事件发布（预留，A3）

**状态**：`task.*` 由后台任务插件（§2.1.1）发布，子代理不再自己定义 EventBus/TaskEventPublisher；
子代理只在 `start/finish_task/report_progress/stop` 处调用任务插件。同步子代理不登记任务，因此不产生 `task.*`。

宿主仍需在 bootstrap 注册 4 个 `EventMapping`（参考 `message.part.delta` 的映射写法
`bootstrap/src/service/startup.rs:1735-1762`），事件才会出现在 SSE。


**TODO（落地时）**：

1. 按 `core-wire/src/events/task/mod.rs` 的 DTO 校正字段（当前 §3.2 的字段表是草案）。
2. 补 `EventMapping`，并决定子会话的 `message.part.*` 是否转发到父会话流（当前 SSE 按 sessionID 路由，
   子会话增量不会进入父会话流；建议只转发 task.* 摘要）。
3. `task.subagent_idle` 与 `session.idle.runningSubagents` 统一为一种空闲语义。
4. 恢复不再有"复用原编号/isRecovery"概念（`run_agent` 每次生成新的 submission/run）。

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

#### 2.5 SessionService / SessionForkService（会话与会话分叉，插件 ID：session_management / session-fork）

子代理的**身份与上下文都来自会话**：普通子代理 `create_session` 时显式指定 `session_id = agent_id`
并挂到父会话下；继承型 fork 用 `fork_session` 从父 agent 的会话分叉，返回的新会话 ID 即子代理 ID。
因此本模块消费的是会话的创建、分叉、查询与转录读取，而不是旧的 `register_cleanup/get_session`。

**依赖的接口方法**（服务槽 `codeagent.context.session` / `codeagent.context.session-fork`）：

| 方法 | 入参 | 返回值 | 调用时机 | 说明 |
|---------|------|--------|---------|------|
| `create_session` | `CreateSessionParams`（`session_id`、`parent_session_id`、`cwd`、`agent`、`permission_mode`、`model`、`workspace_id`、`params` 等） | `Result<SessionHandle, SessionError>` | 普通子代理派发前 | `session_id` 传 `agent_id`（UUID），`parent_session_id` 传父会话；返回 `SessionHandle{context, generation}` |
| `open_session` | `session_id`、`cwd?` | `Result<SessionHandle, SessionError>` | 恢复/续命 | 恢复不是新建；转录不存在返回 `NotFound` |
| `close_session` | `session_id` | `Result<CloseReport, SessionError>` | 子代理收尾 | 租约归零才 dispose；失败返回 `CloseIncomplete` 并附报告 |
| `delete_session` | `session_id` | `Result<(), SessionError>` | 显式清理 | 关会话 + 删元数据 + 删转录；父会话删除**不自动**级联子会话 |
| `get_session_messages` | `session_id`、`revision?` | `Result<MessageView, SessionError>` | 恢复重建 | 读取会话消息视图（子代理自己的会话转录） |
| `fork_session` | 源 `session_id`（= 父 agent_id）、`at_anchor?`、`custom_title?`、`full?` | `Result<SessionId, ForkError>` | 继承型 fork 派发前 | 复制可达消息并重写身份；返回新会话 ID（即 fork 子代理 ID） |
| `list_children` | `parent_session_id` | `Result<Vec<SessionResponse>, ForkError>` | 列表/回收/恢复扫描 | 返回 fork 会话与子 agent 会话（`parent_id == session_id`） |

**关键约束**

1. 会话 ID 必须是 36 位 UUID 形状；`session_id = agent_id` 要求 agent ID 生成器产出 UUID，
   且 `agent_id != parent_agent_id`（Runtime 对 `parent_agent_id == agent_id` 直接 `InvalidInput`）。
2. `create_session` 遇到已存在的 `session_id` 返回 `AlreadyExists`；派发层需先查重或重新生成。
3. 子会话默认不进入导出（`CODEAGENT3_EXPORT_SUBAGENTS` 控制，当前未实现），会话列表/统计需按
   `parent_id` 标注或过滤，避免把子代理会话当成用户会话。
4. 父会话删除/关闭时，子会话不会自动清理：由子代理插件经 `list_children` 找到子会话并逐个
   `delete_session`，失败按“保留并记 WARN、不阻塞父级”处理。
5. 当前 `fork_session` 在 session-management 是桩实现（返回 “session forking is not implemented”），
   继承型 fork 的交付依赖该能力先落地；文档中应作为前置依赖列出，而不是默认可用。

#### 2.6 WorkspaceProvider（工作区管理，插件 ID：core_primitives）

> **实现状态：⛔ 未落地（隔离工作副本，实现设计 N6）。** 本轮继承型执行**不创建**临时 worktree：
> `InheritedResult.workspace_path` 与 `workspace_branch` 恒为 `None`，不得据此认为隔离已经生效；
> 插件也不把 `WorkspaceProvider` 列为上游依赖（`inject` 里没有它）。本节保留设计原文，供后续接入。

**依赖的接口方法**：

| 方法 | 入参 | 返回值 | 调用时机 | 说明 |
|---------|------|--------|---------|------|
| `create_worktree` | cwd: &Path, branch: Option<&str> | `Worktree`（临时工作区，含路径与分支信息） | 继承型子代理创建临时工作区时 | 创建临时工作区 |
| `remove_worktree` | worktree: &Worktree, force: bool | `Result<()>`（有未提交变更且 force=false 时返回 Err） | 任务结束清理时（无变更则清理） | 删除工作区 |
| `has_changes` | worktree: &Worktree | `bool`（true=有未提交变更，保留；false=无变更，可清理） | 任务结束时决定保留或清理 | 检查工作区变更 |
| `get_worktree_path` | worktree: &Worktree | `PathBuf`（临时工作区路径） | 子代理工作目录指向临时工作区时 | 获取工作区路径 |
| 维度 | 说明 |
|------|------|
| 调用时机 | 继承型子代理创建临时工作区时 `create_worktree`；任务结束时 `has_changes` 判断保留或 `remove_worktree` 清理 |
| 数据流向 | cwd → `create_worktree` → 临时工作区；有变更保留并返回路径，无变更清理 |

**子代理场景下的调用说明**：

| 场景 | 调用的方法 | 说明 |
|------|---------|------|
| 派发阶段（继承型fork） | `create_worktree` | 创建临时工作区（继承型默认隔离，创建失败则任务失败，不回退主工作区） |
| 派发阶段（继承型fork） | `get_worktree_path` | 子代理工作目录指向临时工作区 |
| 派发阶段（同步/后台，可选隔离） | `create_worktree` | 调用时要求隔离才创建临时工作区（非继承型默认不隔离） |
| 终态阶段（继承型fork） | `has_changes` | 检查临时工作区是否有未提交变更 |
| 终态阶段（有变更） | 保留并返回路径与分支信息 | 不删除，提示父级合并 |
| 终态阶段（无变更） | `remove_worktree` | 清理临时工作区 |
| 终态阶段（清理失败仍有未提交变更） | 保留，不删除 | 不删除有未提交变更的目录 |
| 恢复阶段 | `get_worktree_path` | 恢复续跑时沿用原临时工作区路径 |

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
3. **模型（本轮三类取值 + effort）**：
   - `inherit` → 父 agent 的 `ModelRef`（`ModelSelector.current(父会话, scope)`；缺失回退 `SessionResponse.model`）。
   - `provider/model` → 按 `/` 拆成 provider + model，直接构造 `ModelRef`。
   - 具体模型 ID（无 `/`）→ `ModelRef{provider_id: 空, model_id}`；需要 agent-runtime 契约允许 provider 为空，
     Loop 转成 `ModelTargetOptions{route: None, model_id: Some(..)}`（model-access 已支持 model_id 单独提供，
     要求作用域内唯一）。
   - **角色别名 `smallModel`/`mainModel`/`deepModel` 暂不支持**：显式返回
     `AgentCoordinationError::UnsupportedModelAlias { alias }`，不静默丢配置、也不回退 `inherit`。
     落地前置是 `ModelSelector.resolve_role` 与 `SessionModelChoice → ModelRef` 转换（实现设计 N9）。
   - **scope（可选参数，先保留）**：`current` 的 `TurnAdmissionScope` 可传可不传；
     传了用 `Owner`，不传等价 `Launcher`（无 owner 过滤）。多 owner 部署前需补 session 级解析或宿主传 owner。


   - 时序：`create_session`（子会话）→ 解析模型 → `run_agent(AgentOptions.model)`。
4. **effort** 映射为 `ModelRef.reasoning_effort`；**max_turns** 映射到 `RunAgentRequest.loop_limits.max_turns`
   （契约变更，见 §11.2.8；`loop_limits` 本轮未落地，见 §3.1.6.12）；fork 未声明时默认 200；`max_turns = 0` 视为非法，拒绝派发。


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
| `run_agent` | `RunAgentRequest { session_id, prompt, agent_options }` | `Result<RunAgentReceipt, AgentError>`（含 `submission_id`、`instance_id`、`Started{run_id}`/`Queued{position}`） | 派发后、执行前 | 受理一次输入；排队输入在出队时才分配 `RunId` |
| `wait_submission` | `session_id: &SessionId, submission_id: &SubmissionId` | `Result<SubmissionReport, AgentError>` | 同步子代理、恢复同步分支 | 等待终态；超时由调用方在 Future 外处理 |
| `status` | `session_id: &SessionId` | `Result<AgentSnapshot, AgentError>` | 查询进度 | 只含身份与忙闲状态（idle/busy/requires_action + loop_status），不含用量 |
| `list` | 无 | `Result<Vec<AgentSnapshot>, AgentError>` | 面板/诊断 | 列出全部已发布实例 |
| `abort` | `session_id: &SessionId` | `Result<AbortReceipt, AgentError>`（`Accepted/AlreadyInterrupting/NotRunning/StaleRun`） | 终止子代理 | 只中断活动 Run；排队输入不受影响 |
| `dispose` | `session_id: &SessionId` | `Result<(), AgentError>` | 子代理终态收尾 | 结算排队输入、移除实例；不卸载、不删除会话 |
| `shutdown` | `mode: ShutdownMode` | `Result<(), AgentError>` | 宿主代次退役 | 由 Runtime 自己在代次清理时调用，子代理不调用 |
| `lifecycle` | 无 | `RuntimeLifecycle`（`Open/Closing/Closed`） | 诊断 | 全局受理门禁状态 |

> **契约（C1，已落地）**：`RunAgentRequest` 增加 `interactive: Option<bool>`（`None` 按 `true` 解析），
> 受理时冻结到 `AgentContext`，并在 `AgentSnapshot` 暴露；`status(session_id)` 可直接查询。详见 §5.7。

**关键约束**

1. **实例复用一致性**：同一 `session_id` 再次 `run_agent` 时，本次请求的**身份字段**必须与实例当前身份一致
   （`agent_id`、`parent_agent_id`、`agent_name`、`agent_type`、`source`、`extras`；由本插件注册的
   `agent-runtime/input-admission` 监听器比对），否则返回 `AgentOptionsConflict`。
   子代理复用“续命”时必须沿用首次派发的配置快照。`model`、`system_prompt`、`tool_policy` 属于运行期旋钮，
   由 Runtime 的默认合并规则刷新（下一个 Run 生效），不参与该比较。
2. **模型**：`AgentOptions.model = None` 表示“不提交模型目标，由模型服务按会话选择或部署默认解析”，
   不是继承父级；父会话模型来源是 `SessionService.get_session(parent_session_id).model{providerID,id,variant}`。
   定义 `model` 为 `"provider/model"` 时按 `/` 切分；`"inherit"` 或裸标识按“未声明”处理（§2.7）。


3. **per-run 预算（契约变更，C-3）**：`RunAgentRequest` 增加 `loop_limits: Option<LoopLimits>`，
   Runtime 透传到 `LoopInput`；Loop 以 `input.loop_limits` 覆盖引擎默认
   （`LoopLimits{max_turns,max_tokens,max_tool_calls,max_continuations}`）。队列中每条输入携带自己的预算。
   子代理把定义 `max_turns` 映射到 `loop_limits.max_turns`；fork 未声明默认 200；`0` 拒绝。
   该字段需在 agent-runtime-contracts + Runtime worker 落地。


4. **终止与清理**：`abort` 只影响活动 Run；`dispose` 才把排队输入结算为 `NotProcessed(Closing)`。
   Runtime 不自动回收实例，子代理终态后必须显式 `dispose(subagent_session_id)`。
5. **报告保留**：`outcome_retention`（默认 3600s）/`outcome_capacity`（默认 1024）之后报 `ReportExpired`；
   通知与结果读取要在保留期内完成。
6. **错误映射**：`AgentError` 变体（`NotFound/RuntimeClosed/InstanceLimit/QueueFull/AgentOptionsConflict/
   CreationTimeout/StaleInstance/ReportExpired/InstanceFaulted/...`）到 `AgentCoordinationError` 的映射见 §3.1.6.9。

