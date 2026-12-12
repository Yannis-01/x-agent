# Agent协同 · Agent Team 设计：上游依赖的数据结构

> 本文是 [Agent协同 · Agent Team（团队）设计](../team.md) 的一部分，包含原设计文档的第 3.1.6.11 节的「3. 上游依赖方法返回值引用的数据结构」。各章内容原样保留，章节编号沿用拆分前的设计文档。

### 3. 上游依赖方法返回值引用的数据结构（消费视图）

> 以下类型均为上游契约定义、本模块消费的"消费视图"：只列出本模块实际读取/写入的字段，权威定义在对应契约 crate（Task 侧见合并设计 §2.5/§2.6）。未给出具体类型的字段以注释说明，实现时以上游为准。

#### 3.1 Task 服务（🟡 契约已合入设计、代码待落地）

```rust
/// 任务编号：全局唯一，按类型前缀 + 随机标识生成（不透明，本模块只做关联键）
pub struct TaskId(/* 不透明 */);

/// 任务登记句柄（`register` 的返回）
pub struct TaskHandle {
    /// 任务编号
    pub task_id: TaskId,
    /// 执行代次（同任务可多次尝试，恢复/续接复用原 `task_id`）
    pub attempt,
    /// 版本号（终态提交按此 CAS）
    pub revision,
}

/// 任务登记（`register` 的入参；团队成员用 `kind = local_agent`）
pub struct TaskRegistration {
    /// 任务类型；子代理/队友为 `local_agent`，工作流为 `local_workflow`，其余按既有类型映射
    pub kind,
    /// 根会话（配额按它原子预留）
    pub root_session_id,
    /// 任务归属会话（成员会话）
    pub owner_session_id,
    /// 父会话（leader 会话），用于事件双路路由
    pub parent_session_id: Option<SessionId>,
    /// 分支标识（回退按分支取消）
    pub branch_id,
    /// 描述（团队成员用 `member_name`）
    pub description,
    /// 保留策略（默认 30 天归档）
    pub retention_policy,
}

/// 配额预留（按根会话原子预留；会话派发默认 10、深度默认 5）
pub struct QuotaReservation { /* 字段以契约为准 */ }

/// 运行资源（`mark_running` 的入参；子会话/工作树等隔离资源）
pub struct RunningResources { /* 字段以契约为准 */ }

/// 任务快照（`mark_running`/`progress`/`get` 的返回）
pub struct TaskSnapshot {
    /// 任务编号
    pub task_id: TaskId,
    /// 当前代次
    pub attempt,
    /// 执行状态（与团队成员档案状态独立）
    pub status: TaskStatus,
    // 其余字段（mode/quota/lease/起止时间/用量等）以上游契约为准
}

/// 任务执行状态（`Stalled` 仅后台化工具使用，成员不进入）
pub enum TaskStatus {
    /// 已登记未启动（隔离资源尚待启动的子代理）
    Pending,
    /// 运行中
    Running,
    /// 停滞（仅后台化工具：约 30 分钟无活动进入，恢复活动回到 `Running`）
    Stalled,
    /// 正常完成（终态）
    Completed,
    /// 执行失败（终态）
    Failed,
    /// 被停止（终态；原因保留主动终止、系统清理、回退等来源）
    Stopped,
}

/// 任务进度（`progress` 的入参）
pub struct TaskProgress {
    /// 累计用量
    pub usage,
    /// 最近工具
    pub last_tool,
    // 其余字段以契约为准
}

/// 终态结果（`finish` 的入参）
pub struct TaskTerminalResult {
    /// 终态（`Completed`/`Failed`/`Stopped` 三选一）
    pub status: TaskStatus,
    /// 终态原因（`Stopped` 必填）
    pub reason,
    /// 输出引用（宿主任命）
    pub output_ref: OutputRef,
    /// 用量
    pub usage,
}

/// 终态回执（`finish` 的返回）
pub struct TerminalReceipt { /* 已成功写入的终态与事件序号 */ }

/// 停止回执（`stop` 的返回；同一已停止任务保持幂等）
pub struct StopReceipt { /* 字段以契约为准 */ }

/// 取消来源（主动终止 / 系统清理 / 回退等）
pub struct CancelOrigin { /* 字段以契约为准 */ }

/// 停止请求回执（`ExecutionHandle::request_stop` 的返回）
pub struct StopRequested { /* 字段以契约为准 */ }

/// 停止结果（`wait_stopped`/`force_stop` 的返回）
pub struct StopOutcome { /* 静止与否、残留资源 */ }

/// 输出引用（`OutputRef` 由宿主分配；`TaskFile`/`SessionTranscript`/`WorkflowArtifact` 等受控引用）
pub struct OutputRef { /* 不透明；对外经适配器投影为 `output_file` */ }

/// 输出读取选项（`read_output` 的入参）
pub struct OutputReadOptions {
    /// 是否阻塞等待
    pub block: bool,
    /// 阻塞超时（默认 30 秒，上限 600 秒，允许 0）
    pub timeout: Duration,
    /// 起始偏移
    pub offset: u64,
    /// 读取上限（单次不超过 8 MB）
    pub limit: u64,
}

/// 输出切片（`read_output` 的返回）
pub struct OutputSlice {
    /// 内容
    pub content,
    /// 已读字节
    pub bytes_read: u64,
    /// 下次读取偏移（`None` 表示无更多）
    pub next_offset: Option<u64>,
    /// 摘要（保尾 8,000 字符、上限 32,000；空内容标记"无输出"）
    pub summary: Option<String>,
    /// 是否截断
    pub truncated: bool,
    /// 读取时的任务状态
    pub status: TaskStatus,
}

/// 恢复候选（来自本插件 `Subagent::query_recovery_candidates(parent_session)`；
/// 只从**进程内派发台账**里 `Failed` 且失败类型已知的记录算出，本模块只消费展示字段）
pub struct RecoveryCandidate { /* task_id/agent_id/label/status/summary 等以契约为准 */ }
```

#### 3.2 工具运行时（✅）

```rust
/// 工具定义（团队注册 `TeamCreate`/`TeamDelete`/`SendMessage` 时构造；`Agent` 工具由 subagent 子模块构造）
pub struct ToolDefinition {
    /// 工具名
    pub name: ToolName,
    /// 用途说明（供模型理解）
    pub description: String,
    /// 入参 JSON Schema
    pub input_schema: Value,
    /// 执行模式推导（可选）：按入参决定 `Parallel`/`Exclusive`
    pub mode: Option<Arc<dyn Fn(&Value) -> Result<ToolExecutionMode, _>>>,
    /// 执行器
    pub executor: ToolExecutor,
    // 其余字段（如 required_capabilities、output_descriptor）本模块不读取，类型以上游契约为准
    // 注意：工具定义**没有**权限字段，权限由 before/guard/ask 三处承担
}

/// 执行器类型
pub type ToolExecutor = Arc<dyn Fn(ToolExecution) -> ToolRuntimeFuture<'static, ToolBodyOutput> + Send + Sync>;

/// 注册句柄（`register` 的返回；本模块只透传给 `unregister`）
pub struct ToolRegistration { /* 字段由 tool-execution-contracts 定义 */ }

/// 预备调用（`prepare` 的产出，`invoke` 的唯一入参；本模块只透传）
pub struct ToolPreparedCall { /* 字段由 tool-execution-contracts 定义 */ }

/// 执行模式（缺省 `Exclusive`）
pub enum ToolExecutionMode {
    /// 可并行
    Parallel,
    /// 独占
    Exclusive,
}

/// `tool.execute.before` 的决策
pub enum PreToolDecision {
    /// 允许
    Allow,
    /// 拒绝
    Deny { reason: String },
    /// 需要人确认
    Ask { reason: String },
}

/// `tool.execute.guard` 的决策（不能 `Ask`）
pub enum ToolGuardDecision {
    /// 允许
    Allow,
    /// 拒绝
    Deny { reason: String },
}

/// `tool.execute.ask` 的收敛结果（single-claim）
pub enum AskResolution {
    /// 已获批准
    Allow,
    /// 被拒绝
    Rejected { reason: String },
    /// 被取消
    Cancelled,
    /// 无人认领（按拒绝处理）
    Unavailable,
}

/// 工具访问策略（白/黑名单来自 `AgentOptions.tool_policy`）
pub struct ToolAccessPolicy { /* 由 ToolAccessPolicy::new(caller, scope, allow, deny) 构造 */ }

/// 可信调用者（Loop 用 `(agent_context.agent_id, session_id)` 铸造）
pub struct TrustedCaller { /* 提供 agent_id() / session_id() / has_capability */ }
```

#### 3.3 权限与审批（✅）

```rust
/// 审批请求视图（`permission.asked` 的载荷同源）
pub struct AskRequestView {
    /// 请求编号（`POST /api/v{1,2}/permission/{requestID}/reply` 的路径参数）
    pub request_id: String,
    /// 当前状态
    pub state: AskState,
    // 其余展示字段（scope/correlation/presentation）以上游契约为准
}

/// 审批答复（leader 侧提交）
pub struct ReplyAsk {
    /// 请求编号
    pub request_id: String,
    /// 命令编号（同一次交互的关联键）
    pub command_id: String,
    /// 答复选择
    pub choice: ReplyChoice,
    /// 附言
    pub message: Option<String>,
}

/// 答复选择
pub enum ReplyChoice {
    /// 本次允许
    Once,
    /// 始终允许（写规则或切模式）
    Always,
    /// 拒绝
    Reject,
}

/// 审批状态
pub enum AskState {
    /// 待答复
    Pending,
    /// 已批准
    Approved,
    /// 已拒绝
    Rejected,
    /// 已取消
    Cancelled,
    /// 已过期（等价于拒绝）
    Expired,
}

/// "始终允许"计划
pub struct AlwaysAuthorizationPlan {
    /// 效果处理器 id（`settings_rule_grant` / `mode_grant`）
    pub handler_id: String,
    /// 计划入参 schema
    pub plan_schema: Value,
    /// 计划参数
    pub parameters: Value,
    /// 授权摘要（给用户看的一句话）
    pub authorization_summary: String,
}

/// "始终允许"效果状态
pub enum AlwaysEffectState {
    /// 未请求
    NotRequested,
    /// 处理中
    Pending,
    /// 已生效
    Applied,
    /// 未生效
    NotApplied,
    /// 结果未知（需查询兜底）
    OutcomeUnknown,
}
```

#### 3.4 上下文附件（✅）

```rust
/// 内置的提供方类型；团队相关常量只有三个（**没有** shutdown_batch）
pub mod attachment_subtype {
    /// 团队上下文（名册/角色）
    pub const TEAM_CONTEXT: &str = "team_context";
    /// 成员消息箱
    pub const TEAMMATE_MAILBOX: &str = "teammate_mailbox";
    /// 成员存活状态
    pub const TEAMMATE_HEARTBEAT_STATUS: &str = "teammate_heartbeat_status";
    // 其余常量（含 STEER 等）由上游定义
}

/// 附件（本模块只产出上述三类，内容是渲染好的文本）
pub struct Attachment {
    /// 提供方类型（决定用哪个序列化服务转成给模型的消息）
    pub subtype: String,
    /// 元数据
    pub content: Value,
    pub is_mute: bool,
    /// 在界面上显示的片段类型
    pub part_kind: Option<PartKind>,
}

/// 组装求值上下文（静态 section 的入参）
pub struct AttachmentContext {
    /// 会话标识（**只有会话，没有 agent_id**）
    pub session_id,
    /// 组装类型
    pub collect_type: CollectType,
    /// 已组装消息
    pub messages,
    /// 上下文窗口
    pub context_window,
    /// 模型
    pub model,
}

/// 组装类型
pub enum CollectType {
    /// 会话创建
    SessionCreate,
    /// 会话恢复
    SessionRestore,
    /// 轮次开始
    TurnStart,
    /// 轮次结束
    TurnEnd,
}

/// `context/attachments` 事件的载荷；**累加式**：订阅方 append 后原样返回
pub struct AttachmentsCollectPayload {
    /// 会话
    pub session_id,
    /// 作用域
    pub scope,
    /// 组装类型
    pub collect_type: CollectType,
    /// 已组装消息
    pub messages,
    /// 查询来源
    pub query_source,
    /// 工具调用上下文
    pub tool_use_context,
    /// 本轮输入
    pub input,
    /// IDE 选区
    pub ide_selection,
    /// 附件累加结果
    pub attachments,
}
```

#### 3.5 会话与元数据（✅）

```rust
/// 建会话参数（派生成员时构造）
pub struct CreateSessionParams {
    /// 成员会话 ID（= `member_agent_id`，必须 UUID 形状）
    pub session_id: Option<SessionId>,
    /// 工作目录（本期与 leader 相同）
    pub cwd,
    /// 工作区标识
    pub workspace_id,
    /// 父会话（= leader 会话）
    pub parent_session_id,
    /// 代理标识
    pub agent,
    /// 模型
    pub model,
    /// 权限策略
    pub permission,
    /// 权限模式（成员派生时取当前会话模式）
    pub permission_mode,
    /// 是否把当前会话设为父会话
    pub set_current_as_parent,
    /// 关闭时先销毁的会话
    pub dispose_session_id,
    /// 附加目录
    pub additional_directories,
    /// 是否禁用持久化
    pub disable_persistence,
    /// 透传参数
    pub params: BTreeMap<String, Value>,
}

/// 会话句柄（`create_session`/`open_session` 的返回）
pub struct SessionHandle {
    /// 会话上下文
    pub context: SessionContext,
    /// 代次（用于判别句柄是否失效）
    pub generation,
}

/// 会话上下文
pub struct SessionContext {
    /// 会话 ID
    pub session_id: SessionId,
    /// 当前工作目录
    pub cwd: PathBuf,
    /// 原始工作目录
    pub original_cwd: PathBuf,
    /// 会话项目目录
    pub session_project_dir: PathBuf,
    /// 父会话
    pub parent_session_id: Option<SessionId>,
}

/// session-meta 值（JSON 形状；本模块写入成员归属指针 `{ team_id, team_name, member_id, member_name, color, role }`）
pub type MetaValue = Value;

/// session-meta 写入参数
pub struct SetSessionMetaParams {
    /// 目标会话
    pub session_id: SessionId,
    /// 归属插件名（本模块固定 `codeagent.team`）
    pub plugin_name: String,
    /// 键名（本模块固定 `membership`）
    pub name: String,
    /// 值（成员归属指针）
    pub value: MetaValue,
}
```

#### 3.6 权限模式（✅）

```rust
/// 权限模式（`context-management-contracts`，serde camelCase）
pub enum PermissionMode {
    /// 工作目录内编辑自动放行
    AcceptEdits,
    /// 全部放行（受 `CODEAGENT_DISABLE_BYPASS_PERMISSIONS_MODE` 约束）
    BypassPermissions,
    /// 默认：需要确认时 `Ask`
    Default,
    /// 不问：`Ask` 直接拒绝
    DontAsk,
    /// 计划模式：只读放行、写拒绝
    Plan,
    /// 自动：交分类器
    Auto,
}

/// 模式选择（`set_session_permission_mode` 的入参；字段以上游契约为准）
pub struct ModeSelection { /* session + 目标模式 */ }

/// 自动模式分类器输出
pub enum AutoClassify {
    /// 允许
    Allow,
    /// 拒绝
    Deny,
    /// 仍需人确认
    Ask,
}
```

#### 3.7 成员运行（✅ 逐字）

```rust
/// 成员一轮工作的受理请求
pub struct RunAgentRequest {
    /// 成员会话
    pub session_id: SessionId,
    /// 输入（`{ text, parts }`）
    pub prompt: Prompt,
    /// 代理选项（团队成员用团队身份）
    pub agent_options: AgentOptions,
    /// `None`/`Some(true)` = 插队；`Some(false)` = 排队等当前 Run 结束
    pub steer: Option<bool>,
}

/// 代理选项（团队成员固定 `agent_type = "teammate"`、`source = "team"`）
pub struct AgentOptions {
    /// 成员标识（= 成员会话 ID）
    pub agent_id: AgentId,
    /// 父代理（leader），不得等于 `agent_id`
    pub parent_agent_id: Option<AgentId>,
    /// 成员名
    pub agent_name: String,
    /// 自由标签，Runtime 不解释
    pub agent_type: String,
    /// 系统提示
    pub system_prompt: String,
    /// 团队身份四键：`codeagent.team.name`/`.member`/`.color`/`.role`；参与实例复用比较
    pub extras: AgentExtras,
    /// 工具白/黑名单（团队成员的工具面裁剪落在这里）
    pub tool_policy: Option<ToolPolicy>,
    /// 模型
    pub model: Option<ModelRef>,
    /// 来源（团队成员为 `"team"`）
    pub source: String,
}

/// 受理回执
pub struct RunAgentReceipt {
    /// 提交编号（`wait_submission` 的入参之一）
    pub submission_id: SubmissionId,
    /// 实例编号
    pub instance_id: AgentInstanceId,
    /// 受理结果
    pub disposition: RunDisposition,
}

/// 受理结果
pub enum RunDisposition {
    /// 已开始
    Started { run_id: RunId },
    /// 已排队
    Queued { position: usize },
}
```

---
