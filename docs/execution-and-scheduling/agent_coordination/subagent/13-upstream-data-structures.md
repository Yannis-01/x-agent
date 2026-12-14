# Agent协同 · 子代理设计：上游依赖的数据结构

> 本文是 [Agent协同 · 子代理（Subagent）设计](../subagent.md) 的一部分，包含原设计文档的第 3.1.6.11 节的「3. 上游依赖方法返回值引用的数据结构」。各章内容原样保留，章节编号沿用拆分前的设计文档。

### 3. 上游依赖方法返回值引用的数据结构

> 以下数据结构为**本模块消费的上游 trait 类型**——权威定义在上游插件文档，本小节只定义本模块消费的字段视图。`AgentDefinition` 由 `subagent_management` 提供（见 §3.7），本模块不重复定义；`SubagentStatus`/`SubagentForm`/`DispatchInput`/`DispatchResult` 等自有类型亦不重复。

#### 3.1 ToolRuntimeService 相关（来自 tool_execution 插件）

> v2 没有 `ToolExecutor::execute(calls)` 管线，也没有 `ToolDefinition.check_permissions`。
> 工具通过 `ToolRuntimeService`（同时实现 `ToolCatalog` 与 `ToolGateway`）注册与执行，
> 权限由 `ToolAccessPolicy/TrustedCaller` 与 guard/审批绑定裁决。

```rust
/// 服务槽：ToolRuntimeService，Service::NAME = "codeagent.tool.runtime"

/// —— ToolCatalog：注册与查询 ——
pub trait ToolCatalog {
    fn register(&self, scope: &ScopeKey, definition: ToolDefinition, options: ToolRegistrationOptions)
        -> Result<ToolRegistration, ToolRuntimeError>;
    fn unregister(&self, registration: &ToolRegistration) -> Result<bool, ToolRuntimeError>;
    fn schemas(&self, query: &ToolSchemaQuery) -> Result<ToolSchemaSnapshot, ToolRuntimeError>;
    fn lookup(&self, name: &ToolName, access: &ToolAccessPolicy) -> Result<Option<ToolInfo>, ToolRuntimeError>;
}

pub struct ToolDefinition {
    pub name: ToolName,                 // 工具名（注册表键），子代理工具名 "Agent"
    pub description: String,
    pub input_schema: Value,
    pub effect: ToolEffect,             // ReadOnly | Mutating（注册元数据，不是权限判定）
    // 其余字段见契约；工具定义不含 checkPermissions
}

/// —— ToolGateway：准备与执行（两步式，凭据不可伪造）——
pub trait ToolGateway {
    fn prepare<'a>(&'a self, call: ToolCall, context: ToolCallContext) -> ToolPreparationFuture<'a>;
    fn execution_mode(&self, prepared: &ToolPreparedCall) -> Result<ToolExecutionMode, ToolRuntimeError>;
    fn invoke<'a>(&'a self, prepared: ToolPreparedCall) -> ToolRuntimeFuture<'a, Arc<ToolInvocationResult>>;
    fn reject<'a>(&'a self, call: ToolCall, context: ToolCallContext, error: ToolRuntimeError)
        -> ToolRuntimeFuture<'a, Arc<ToolInvocationResult>>;
}

pub struct ToolCall { pub call_id: ToolCallId, pub name: ToolName, pub arguments: Value }
pub struct ToolCallContext { /* CallContext + ToolAccessPolicy */ }
pub enum ToolPreparation { Ready(ToolPreparedCall), Finished(Arc<ToolInvocationResult>) }
pub enum ToolExecutionMode { Parallel, Exclusive }
pub enum ToolRuntimeError { Cancelled, Timeout, Execution { .. }, Unavailable, /* ... */ }

pub struct ToolInvocationResult { /* call, caller, effective_arguments, registration, outcome, execution, ... */ }
pub enum ToolOutcome { Completed(ToolOutput), Denied { reason: String, .. } }

/// —— 权限对象 ——
pub struct ToolAuthority;
impl ToolAuthority {
    pub fn caller(&self, agent: AgentId, session: SessionId, capabilities: Vec<ToolCapability>)
        -> Result<TrustedCaller, ToolAccessError>;
    pub fn root_scope(&self) -> ScopeKey;
    pub fn child_scope(&self, parent: &ScopeKey) -> Result<ScopeKey, ToolAccessError>;
}

impl ToolAccessPolicy {
    pub fn new(caller: TrustedCaller, scope: ScopeKey, allow: Option<BTreeSet<ToolName>>,
               disallow: BTreeSet<ToolName>) -> Result<Self, ToolAccessError>;
    pub fn permits_name(&self, name: &ToolName) -> bool;
}

/// —— 绑定：注册在 ToolRuntimeService 上，不在工具定义里 ——
/// guard（只可拒绝）/ before / after / rewrite / ask；工具定义自带执行体
pub struct ToolGuardBinding { /* ... */ }

/// —— 任务登记相关（经 `TaskRuntimePort`，见 §11.2.1.1）——
pub struct TaskEntry { pub task_id: TaskId, pub output_path: PathBuf }
pub type TaskId = String;
pub enum TaskStatus { Pending, Running, Stalled, Completed, Failed, Stopped }
```

**说明**

1. 子代理工具注册 = 一次 `register(scope, ToolDefinition, options)`，执行体写在 `ToolDefinition` 内；
   不是"工具类实现 execute() 方法"，也没有独立的执行绑定（`register_execution`）。
2. 工具调用执行时，Loop 用 `(agent_context.agent_id, LoopInput.session_id)` 铸造 `TrustedCaller`，
   再用 `AgentOptions.tool_policy` 构造 `ToolAccessPolicy`；父级已批准不构成子代理工具调用的免检依据。
3. `ToolPreparedCall` 是进程内准备凭据，只可由 `prepare` 产生；不要把 `ToolInvocationResult` 当权限凭据。

> **旧稿说明（A5）**：以下类型视图是旧权限模型的草案，已被 §2.2 取代。实际契约是
> `permission`/`authorization_and_approval` 服务 + Tool Runtime 的 guard/ask 绑定；本小节在落地时删除或改写。

#### 3.2 PermissionDecision 相关（来自 authorization_and_approval 插件）

```rust
/// 权限决策结果（来自 authorization_and_approval）
/// check 返回
pub enum Decision {
    /// 允许执行
    Allow,
    /// 拒绝执行
    Deny,
    /// 需询问用户（经审批链路回流）
    Ask,
    /// 取消（如执行单元已中止时拒绝，team 判定链③已中止检查映射此态）
    Cancel,
    /// 透传（无规则命中，交由下一步判定）
    Passthrough,
}

/// 权限询问记录（来自 authorization_and_approval）
/// create_request 返回
pub struct Permission {
    /// 询问标识
    pub request_id: String,
    /// 状态（pending/replied）
    pub status: String,
    /// 询问类型（tool/plan/sandbox 等）
    pub kind: String,
}

/// 权限询问请求（来自 authorization_and_approval）
/// create_request 入参
pub struct PermissionRequest {
    /// 工具名
    pub tool_name: String,
    /// 工具输入
    pub input: Value,
    /// 上下文
    pub context: ToolContext,
}

/// 权限回复（来自 authorization_and_approval）
/// reply 入参
pub struct Reply {
    /// 回复类型（once=本次允许 / always=始终允许写规则 / reject=拒绝）
    pub reply_type: String,
    /// 附加消息
    pub message: Option<String>,
}

/// 权限模式（来自 authorization_and_approval）
/// is_mode_available 入参
pub type Mode = String;
```

> **旧稿说明（A3）**：v2 没有 EventBus 服务，事件经 `ctx.emit` 发布；以下 Event 类型视图仅保留
> 作为"预留事件"的字段参考，落地时以 `core-wire` DTO 为准（见 §2.3/§3.2）。

#### 3.3 事件视图（旧稿保留；v2 以 `core-wire` 为准，无 EventBus 服务）

```rust
/// 事件（来自 core_primitives）
/// publish 入参
pub struct Event {
    /// 事件类型（task.started/task.progress/task.notification/task.subagent_idle/message.part.delta/session.created/session.destroyed）
    pub event_type: String,
    /// 事件负载（JSON）
    pub payload: Value,
}

/// 订阅句柄（来自 core_primitives）
/// subscribe 返回 / unsubscribe 入参
pub struct Subscription {
    /// 订阅的事件类型
    pub event_type: String,
    /// 订阅标识（取消订阅时用）
    pub subscription_id: u64,
}

/// 事件处理器（来自 core_primitives）
/// subscribe 入参
pub type Handler = Arc<dyn Fn(&Event) + Send + Sync>;
```

#### 3.4 SettingsProvider 相关（来自 configuration_and_feature_flags 插件）

```rust
/// 配置（来自 configuration_and_feature_flags）
/// get_settings 返回
pub struct Settings {
    /// 嵌套深度上限（默认 5，CODEAGENT_MAX_NESTED_AGENT_DEPTH）
    pub max_nested_agent_depth: u32,
    /// 会话并发子代理上限（默认 10，CODEAGENT_MAX_RUNNING_SUBAGENTS_PER_SESSION）
    pub max_running_subagents_per_session: u32,
    /// 单次并行工具调用上限（默认 10，CODEAGENT_MAX_PARALLEL_TOOL_CALLS）
    pub max_parallel_tool_calls: u32,
    /// 是否禁用后台任务（CODEAGENT3_DISABLE_BACKGROUND_TASKS）
    pub disable_background_tasks: bool,
}

/// 配置来源（来自 configuration_and_feature_flags）
/// get_settings_file_path 入参
pub enum Source {
    /// 用户级配置
    User,
    /// 项目级配置
    Project,
    /// 本地级配置
    Local,
}

/// 数据目录类型（来自 configuration_and_feature_flags）
/// get_data_dir 入参
pub enum DataDirKind {
    /// 会话记录目录（子会话转录存储位置）
    SessionRecords,
    /// 代理定义目录
    AgentDefinitions,
}
```

#### 3.5 会话与会话分叉相关（来自 session / session-fork 插件）

> 子代理的“会话”就是 Runtime 的调度单位，也是**子代理标识的来源**：普通子代理用
> `create_session` 指定 `session_id = agent_id`；继承型 fork 用 `fork_session` 返回的新会话 ID
> 作为 `agent_id`。详见 §3.1.6.1 第 6 条与 §3.1.6.3 第 6 节。

```rust
/// 服务槽：SessionService，Service::NAME = "codeagent.context.session"
/// 创建会话（同步注册 + 异步初始化）
pub struct CreateSessionParams {
    pub session_id: Option<SessionId>,        // 显式指定；普通子代理传 agent_id（必须是合法 UUID）
    pub cwd: Option<PathBuf>,
    pub workspace_id: Option<WorkspaceId>,
    pub parent_session_id: Option<SessionId>, // 父会话；普通子代理必填
    pub agent: Option<String>,                // 代理名/类型标签，原样进入 session/created
    pub model: Option<String>,
    pub permission: Option<Value>,
    pub permission_mode: Option<PermissionMode>,
    pub set_current_as_parent: bool,
    pub dispose_session_id: Option<SessionId>,// 创建前销毁旧会话（切换场景）
    pub additional_directories: Vec<PathBuf>,
    pub disable_persistence: bool,
    pub params: BTreeMap<String, Value>,      // 原样进入 session/created，会话插件不解释
}

/// create_session 返回
pub struct SessionHandle {
    pub context: SessionContext,             // { session_id, cwd, original_cwd, session_project_dir, parent_session_id }
    pub generation: u64,
}

/// 其他常用方法
pub trait SessionApi {
    fn create_session(&self, params: CreateSessionParams) -> BoxFuture<'_, Result<SessionHandle, SessionError>>;
    fn open_session<'a>(&'a self, session_id: &'a SessionId, cwd: Option<PathBuf>) -> BoxFuture<'a, Result<SessionHandle, SessionError>>;
    fn close_session<'a>(&'a self, session_id: &'a SessionId) -> BoxFuture<'a, Result<CloseReport, SessionError>>;
    fn delete_session<'a>(&'a self, session_id: &'a SessionId) -> BoxFuture<'a, Result<(), SessionError>>;
    fn get_session_messages(&self, session_id: &SessionId, revision: Option<&MessageRevision>) -> Result<MessageView, SessionError>;
}

pub enum SessionError {
    InvalidInput(String), AlreadyExists, NotFound,
    StaleRevision { expected: MessageRevision, actual: MessageRevision },
    PersistenceDisabled, PersistenceFenced, FileAlreadyExists(PathBuf),
    Transcript(TranscriptError), CloseIncomplete(CloseReport), Internal(String),
}

/// 服务槽：SessionForkService，Service::NAME = "codeagent.context.session-fork"
/// 从源会话分叉：流式复制可达消息并重写身份，返回新会话 ID（已同步注册，可立即使用）
pub trait SessionForkApi: Send + Sync {
    fn fork_session<'a>(
        &'a self,
        session_id: &'a SessionId,            // 被分叉的源会话；子代理场景传父 agent 的 session_id（=父 agent_id）
        at_anchor: Option<MessageAnchor>,     // None：在最新消息处分叉
        custom_title: Option<String>,
        full: Option<bool>,                   // true：保留完整消息链；None/false：只复制可达消息
    ) -> BoxFuture<'a, Result<SessionId, ForkError>>;

    fn list_children<'a>(&'a self, session_id: &'a SessionId) -> BoxFuture<'a, Result<Vec<SessionResponse>, ForkError>>;
}

pub enum ForkError { SessionNotFound, AnchorNotFound, InvalidInput(String), Persistence(String) }
```

**约束**

1. **会话 ID 必须是 36 位 UUID 形状**（8-4-4-4-12 hex，大小写不敏感），否则转录布局与 `create_session` 校验拒绝；
   因此“`agent_id` 即子会话 ID”要求 `agent_id` 生成器直接产出 UUID。
2. `create_session` 显式 `session_id` 已存在时返回 `SessionError::AlreadyExists`；子代理需先查重或重新生成。
3. `list_children(parent_session_id)` 同时返回 fork 会话与子 agent 会话，可作为子代理列表/回收的权威来源。
4. `fork_session` 与 `session-worktree` 在 session-management 中**均已实现**：分叉产出的子会话由
   会话服务直接驱动；继承型子代理的隔离副本经 `session-worktree` 建立与收尾（见 §2.6）。
   本节的 `WorkspaceProvider` 类型是旧设计原文，实际接口以 `SubagentWorkspacePort` 为准。

#### 3.6 WorkspaceProvider 相关（旧设计原文，已由 `SubagentWorkspacePort` 取代）

```rust
/// 临时工作区（来自 core_primitives）
/// create_worktree 返回
pub struct Worktree {
    /// 临时工作区路径
    pub path: PathBuf,
    /// 分支信息（有变更时保留并返回，父级决定是否合并）
    pub branch: Option<String>,
}
```

#### 3.7 subagent-management 相关（来自 subagent-management-contracts）

```rust
/// 服务槽：SubagentCatalogService，Service::NAME = "codeagent.subagent.catalog"
pub struct AgentDefinition {
    pub name: String,
    pub description: String,
    pub source: AgentSource,
    pub path: String,              // 仅展示用，不能作为文件路径
    pub system_prompt: String,     // frontmatter 之后的正文
    pub config: AgentConfig,
}

pub struct AgentConfig {
    pub mode: AgentMode,                    // 默认 Subagent
    pub tools: Option<Vec<String>>,         // None = 继承全部
    pub disallowed_tools: Vec<String>,      // 排除项，覆盖白名单
    pub model: Option<String>,              // "inherit" 或 "provider/model"
    pub effort: Option<AgentEffort>,
    pub max_turns: Option<u32>,
    pub memory: Option<AgentMemory>,
    pub permission_mode: Option<AgentPermissionMode>, // None = 继承父会话
    pub skills: Vec<String>,
    pub mcp_servers: Vec<AgentMcpServer>,   // Named / Inline
    pub hooks: BTreeMap<String, serde_json::Value>,
    pub background: bool,
    pub isolation: Option<AgentIsolation>,  // 目前只有 Worktree
    pub color: Option<String>,
    pub initial_prompt: Option<String>,     // 仅 Primary 模式使用
}

pub enum AgentSource { Builtin, Plugin, Project, User }
pub enum AgentMode { Subagent, Primary, All }
pub enum AgentPermissionMode { Default, Plan, AcceptEdits, DontAsk, BypassPermissions, Auto }
pub enum AgentIsolation { Worktree }
pub enum AgentEffort { Low, Medium, High, Max, Xhigh, Level(u32) }
pub enum AgentMemory { User, Project, Local }
pub enum AgentMcpServer { Named(String), Inline(BTreeMap<String, serde_json::Value>) }

pub struct AgentFields {          // create/update 入参，None=不写入
    pub description: Option<String>,
    pub system_prompt: Option<String>,
    pub tools: Option<Vec<String>>,
    pub model: Option<String>,
    pub color: Option<String>,
}

pub enum AgentCatalogError {
    NotFound(String), Invalid(String, String), Conflict(String),
    Unsupported(String), Unavailable(String),
}

// 目录服务：list/get/create/update/remove/register_provider
```


#### 3.8 agent_runtime 相关（来自 agent_runtime 插件）

> v2 的 Runtime 以 **会话** 为调度单位：一个 `SessionId` 对应一个 Agent 实例与一条 FIFO 输入队列；
> 没有 `RunContext/RunResult/RunBudget/RunId` 入参，也没有 `create_run/cancel_run/get_run_state`。
> 以下类型全部来自 `agent-runtime-contracts`，本模块只消费、不重复定义。

```rust
/// 服务槽：AgentRuntimeService，Service::NAME = "agent_runtime"
/// 提交输入
pub struct RunAgentRequest {
    pub session_id: SessionId,
    pub prompt: Prompt,                 // { text: String, parts: Vec<PromptPart> }，v2 Loop 只消费 text
    pub agent_options: AgentOptions,
    pub steer: Option<bool>,            // 插队语义；None 由 Runtime 取缺省
    pub loop_limits: Option<LoopLimits>, // 本次 Run 的预算；None = 引擎默认（契约变更）
}


/// 实例配置（同一会话复用实例时，身份字段须一致，否则 AgentOptionsConflict；运行期旋钮由准入阶段刷新）
pub struct AgentOptions {
    pub agent_id: AgentId,
    pub parent_agent_id: Option<AgentId>,   // 子代理必填；不得等于 agent_id
    pub agent_name: String,
    pub agent_type: String,                 // 自由标签，Runtime 不解释
    pub agent_kind: Option<AgentKind>,       // 派发形态：None = 主代理；Some = 同步 / 后台 / 继承型 fork 子代理
    pub system_prompt: String,              // ContextService 存在时由 prompt 插件接管，本字段兜底
    pub extras: AgentExtras,                // BTreeMap<String, Value>，键带命名空间前缀
    pub tool_policy: Option<ToolPolicy>,    // allow/deny + allow_background；None = 不施加工具约束
    pub model: Option<ModelRef>,            // provider 可为空（具体模型 ID 由模型服务按作用域解析）；None = 未声明
    pub source: String,                     // 来源标识：compact、team；子代理统一为 subagent
}

/// 受理回执：Queued 时 run_id 尚未分配
pub struct RunAgentReceipt {
    pub submission_id: SubmissionId,
    pub instance_id: AgentInstanceId,
    pub disposition: RunDisposition,        // Started { run_id } | Queued { position }
}

/// 等待终态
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
    NotProcessed(NotProcessedReason),       // Failed { run_id, errors } | StartFailed | Faulted | Closing
}
pub struct RunReport {
    pub run_id: RunId,
    pub outcome: LoopOutcome,               // Completed | Stopped | Interrupted | Failed
    pub reply: Option<String>,
    pub stop_reason: Option<StopReason>,
    pub turn_count: usize,
    pub usage: UsageSummary,
    pub safe_exit: bool,
    pub errors: Vec<LoopError>,
}

/// 取消与状态
pub struct AbortReceipt {
    pub instance_id: AgentInstanceId,
    pub run_id: Option<RunId>,
    pub disposition: AbortDisposition,      // Accepted | AlreadyInterrupting | NotRunning | StaleRun
}
pub struct AgentSnapshot {
    pub identity: AgentIdentity,            // { runtime_id, session_id, agent_instance_id }
    pub agent_state: AgentState,            // { status: Idle|Busy|RequiresAction, loop_status, agent_status }
    pub interactive: bool,                  // 进程启动方式决定的交互式语义（§5.7）
}

/// 运行预算：`RunAgentRequest.loop_limits: Option<LoopLimits>` 按 Run 传入（None = 引擎默认）；
/// `LoopLimits{max_turns, max_tokens, max_tool_calls, max_continuations}`。
```

**要点**

1. 子代理调用 Runtime 只需两步：`run_agent(RunAgentRequest)` 受理 →（同步形态）`wait_submission(session_id, submission_id)` 取终态；后台形态不等待。
2. `run_id` 由 Runtime 在出队时分配，子代理只持有 `submission_id` 与（可选）回执里的 `run_id`。
3. 终止按会话粒度：`abort(session_id)` 只中断**活动 Run**，排队输入不受影响；要彻底停止必须 `dispose(session_id)`（把排队输入结算为 `NotProcessed(Closing)`）。
4. Runtime **不会自动回收实例**：子代理终态后由子代理插件显式 `dispose(subagent_session_id)`，并对 `NotFound/Disposed` 幂等处理。
5. 报告保留 `outcome_retention`（默认 3600s）与 `outcome_capacity`（默认 1024）之后报 `ReportExpired`；子代理应在保留期内完成通知与结果读取。

---

