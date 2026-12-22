# Agent协同 · 子代理设计：类或组件设计（结构树与核心 trait）

> 本文是 [Agent协同 · 子代理（Subagent）设计](../subagent.md) 的一部分，包含原设计文档的第 3.1.6.4 节的「1. 子模块结构树」与「2. 核心 trait 设计」。各章内容原样保留，章节编号沿用拆分前的设计文档。

## 3.1.6.4 类或组件设计

> **cloudmodeling 类图说明**：Rust trait/struct 不适用 UML 类图，本节用文本结构树（模块结构树）+ Rust trait/struct 代码块替代 UML 类图。`SubagentCoordinator`/`SubagentPorts` 聚合结构 + 五层内部 trait + 上游 trait 关系见 §2.1「聚合结构（契约服务槽 + 插件侧协调器）」与 §2.2 `Subagent` trait 代码块。

### 1. subagent 子模块结构树

```text
crates/core/contracts/agent-coordination-contracts/         # 本仓契约 crate（裁决 3：原稿写"外仓"，已修订）
├── Cargo.toml                  # name = agent-coordination-contracts
└── src/
    ├── lib.rs                  # 模块声明与根级重导出
    ├── services.rs             # AgentCoordinationService（Service::NAME = "codeagent.agent.coordination"）
    ├── error.rs                # AgentCoordinationError：32 个变体 + 稳定 code()
    ├── ports.rs                # TaskRuntimePort + 任务值类型（TaskId/TaskHandle/TaskRegistration/
    │                           # TaskProgress/TaskTerminalResult/TaskSnapshot/TaskError/QuotaReservation/
    │                           # CancelOrigin/OutputRef）
    ├── approval.rs             # ApprovalReplyPort + ApprovalChoice/ApprovalReplyError/UnavailableApprovalReply
    ├── subagent/
    │   ├── mod.rs
    │   ├── type.rs             # DispatchInput/DispatchResult/SyncResult/BackgroundResult/InheritedResult/
    │   │                       # SubagentTask/SubagentResult/SubagentStatus/SubagentForm/RecoveryCandidate/
    │   │                       # RecoveryAttempt/RecoveryPipelineResult/SubagentMetadata/SubagentMetadataLocation 等
    │   └── api.rs              # Subagent trait（8 个方法，全部 BoxFuture）+ SubagentMetadataStore trait（2 个方法）
    └── team/                   # 团队契约（见团队文档）
        ├── mod.rs
        ├── type.rs
        └── api.rs

crates/core/plugins/execution-and-scheduling/agent-coordination/
├── Cargo.toml                  # package.metadata.codeagent：domain=execution-and-scheduling, plugin_id=agent_coordination
├── src/plugin.rs               # Cordis 入口：inject 声明九个必需 + 可选服务；apply 顺序注册工具/发布服务槽/注册静态段，
│                               # 并登记一个有序 defer（注销工具 → drain_registration → 成员台账 drain → 注销静态段）
├── src/plugin/factory.rs       # Factory / Activation
├── src/config.rs               # AgentCoordinationConfig（teams_root）+ GateSettings（门控阈值与环境变量）
├── src/error.rs                # 上游错误 → AgentCoordinationError 的映射
├── src/context.rs              # 可信调用方视图（CallerView）
├── src/descriptor.rs           # PLUGIN_ID / DESCRIPTOR（catalog 反查）
├── src/ports/
│   ├── mod.rs                  # 端口实现模块声明（重导出 TaskJobsRuntime / SessionWorktreeWorkspace）
│   ├── session_worktree.rs     # SessionWorktreeWorkspace：隔离工作副本端口 → 会话 worktree 服务
│   └── task_jobs.rs            # TaskJobsRuntime：把 TaskRuntimePort 映射到任务注册表（is_available 恒 true）
├── src/tools/                  # 四个工具定义与执行体
│   ├── mod.rs
│   ├── agent_tool.rs           # Agent：普通派发 + 团队派生（团队开关关闭时该分支固定 feature_disabled）
│   ├── team_tools.rs           # TeamCreate（Exclusive 执行模式）/ TeamDelete
│   └── message_tool.rs         # SendMessage
├── src/subagent/
│   ├── mod.rs                  # 模块声明、对外重导出与跨层不变量（裁决 47–51）
│   ├── coordinator.rs          # SubagentCoordinator：持 SubagentPorts，按 plan.form 选执行实现
│   ├── types.rs                # 进程内状态：DispatchPlan / DispatchRecord / ParentSessionState
│   ├── definition/             # 定义层：mod（trait + DefinitionLayer）/ model（模型与角色别名）/ tools（C-3 裁剪）/ presenter（配置快照）
│   ├── dispatch/               # 派发层：mod（形态判定与门控入口）/ gate（DispatchGate：并发 + 深度 + 记录表，同一把锁）
│   ├── execution/              # 执行层
│   │   ├── mod.rs              # SubagentExecution trait + 各形态再导出
│   │   ├── forms/              # 一种 SubagentForm 一个文件：sync / background / fork（两种 fork 共骨架）
│   │   ├── session.rs          # 建子会话 + 权限模式映射
│   │   ├── options.rs          # 计划 → AgentOptions 的唯一装配点（执行形态与续命共用）
│   │   ├── isolation.rs        # 工作副本的检查 / 建立 / 收尾
│   │   ├── submission.rs       # 提交运行并把受理回执写回台账
│   │   ├── activation.rs       # Activations：受理后的等待与结算（同步形态在 sync 内联完成）
│   │   └── task/               # 任务登记簿接缝：registration / progress / cancel
│   ├── result/                 # 结果层：mod（SubagentResults + ResultLayer）/ ledger（落盘与淘汰）/ metadata（元数据落盘）/ outcome（报告投影）
│   └── recovery/               # 恢复层：mod（端口 + 续命/投递）/ candidates（候选与批量恢复）
├── src/team/                   # 团队六层与编排（archive/mailbox/identity/location/lifecycle/approval、
│                               # members/membership 指针/liveness/shutdown/recovery/attachments）；详见团队文档
└── tests/                      # 集成 tests/plugin.rs、tests/contract.rs 等；单元 tests/unit/；夹具 tests/support|fixtures/
```

> **对标原稿的删改**：原稿 `subagent/api.rs` 的职责写作"2 个恢复接口路由 + 5 类 SSE 事件发布"——该文件
> 在本仓契约 crate 里只有 `Subagent` trait，REST 路由与 SSE 发布**均未落地**（实现设计 N1/N2）；
> 原稿列的"并行工具上限计数"不在本模块（见 §3.1.6.1 §2.3）。团队子模块的文件（`team/members.rs` 等）
> 只在团队文档中列树。

### 2. 核心 trait 设计

#### 2.1 聚合结构（契约服务槽 + 插件侧协调器）

```rust
// —— 契约 crate：crates/core/contracts/agent-coordination-contracts/src/services.rs ——
/// 协同层对外发布的服务；只持有两个领域端口，不解释端口行为。
pub struct AgentCoordinationService {
    /// 子代理端口。
    pub subagent: Arc<dyn Subagent>,
    /// 团队端口（见团队文档）。
    pub team: Arc<dyn AgentTeam>,
}

impl cordis_rs::Service for AgentCoordinationService {
    /// 服务槽名：不带预留期的 `.v0` 后缀。
    const NAME: &'static str = "codeagent.agent.coordination";
}

/// 元数据存储的独立服务槽：只读消费方（`session.children`）无需依赖整个协同服务。
pub struct SubagentMetadataService {
    /// 元数据存储端口。
    pub metadata_store: Arc<dyn SubagentMetadataStore>,
}

impl cordis_rs::Service for SubagentMetadataService {
    const NAME: &'static str = "codeagent.agent.subagent-metadata";
}

// —— 插件 crate：src/subagent/coordinator.rs ——
/// 协调器的上游依赖，全部按 trait 注入；三种执行形态**各自**一个 `Arc<dyn SubagentExecution>`。
pub struct SubagentPorts {
    pub definition: Arc<dyn SubagentDefinition>,
    pub dispatch: Arc<dyn SubagentDispatch>,
    pub sync: Arc<dyn SubagentExecution>,
    pub background: Arc<dyn SubagentExecution>,
    pub inherited: Arc<dyn SubagentExecution>,
    pub results: Arc<dyn SubagentResults>,
    pub recovery: Arc<dyn SubagentRecovery>,
    pub task_runtime: Arc<dyn TaskRuntimePort>,
    /// 不是端口而是服务句柄：同一进程只应有一个运行时实例。
    pub runtime: Arc<AgentRuntimeService>,
}

/// 子代理协调器：自己不持可变状态（台账在门控里，运行状态在运行时里，任务状态在任务端口里）。
pub struct SubagentCoordinator {
    /// 全部注入的上游依赖；构造之后不再变化。
    ports: SubagentPorts,
}

impl SubagentCoordinator {
    /// 按执行形态取实现：三种实现各自注入，协调器只做选择（不再有对外三态方法）。
    fn execution(&self, form: SubagentForm) -> &Arc<dyn SubagentExecution> {
        match form {
            SubagentForm::Sync => &self.ports.sync,
            SubagentForm::Background => &self.ports.background,
            SubagentForm::InheritFork => &self.ports.inherited,
        }
    }
}

// —— 插件 crate：src/subagent/dispatch/gate.rs ——
/// 门控：每父会话的运行计数与派发记录 + 每子代理的深度台账；槽位释放时计数递减。
pub struct DispatchGate { /* 内部为 Arc<Counters>：sessions + depths + limits */ }

// —— 插件 crate：src/subagent/types.rs ——
/// 单个父会话的状态；记录在终态之后仍保留（结果、终止与恢复都要读它）。
pub struct ParentSessionState {
    /// 当前运行中的子代理数（= 已占用且未释放的门控槽位数）。
    pub running: u32,
    /// 该父会话名下所有子代理的派发记录，按子代理标识排序。
    pub records: BTreeMap<AgentId, DispatchRecord>,
}
```

> **与设计原稿的差异（裁决 8/13）**：原稿把"任务表 + 并发计数 + 恢复候选"写在聚合结构的
> `sessions: RwLock<HashMap<SessionId, ParentSessionState>>` 上，且恢复候选来自父会话转录扫描。
> 实际由 `DispatchGate` 自持**进程内派发台账**：`DispatchRecord` 是唯一事实源（含 `DispatchPlan`
> 快照，续命按它原样重建 `AgentOptions`）；恢复候选取**状态为 `Failed` 且 `error_type ∈ {rate_limit,
> api_error, no_response_requested}`** 的记录，以及 `Terminated` + `process_crashed`（重启中断）——其余
> `Terminated` 记录可续命（`resume_stopped`）但不是候选，`Completed`/`Running` 同理。派发台账另有一份**跨重启落盘副本**（`{session_data_dir(父会话)}/subagents/agent-<id>.ledger.json`，与 `meta.json`、子代理转录同一目录）：终态写盘后记录从内存删除，读取/候选/续命在内存未命中时回读同一份文件；上一进程遗留的 `Pending`/`Running` 投影为 `Terminated` + `process_crashed`。详见 `docs/superpowers/specs/2026-12-10-cross-restart-dispatch-ledger-design.md`。

#### 2.2 Subagent trait（对外接口，8 个方法）

```rust
// crates/core/contracts/agent-coordination-contracts/src/subagent/api.rs
/// 端口方法的返回 Future（对象安全；不是 `async fn in trait`，也不用 `#[async_trait]`）。
/// 实现方返回 `Box::pin(async move { .. })`，生命周期 `'a` 同时覆盖 `&'a self` 与借用的入参。
pub type BoxFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

/// 子代理端口：派发、终止、续命、恢复与查询。实现方是 agent_coordination 插件。
pub trait Subagent: Send + Sync {
    /// 派发：定义解析 → 门控 → 派生 agent_id → create_session/fork_session → run_agent；
    /// 同步形态在本方法内阻塞到结束，后台与继承型受理后立即返回。
    /// 返回 [`DispatchResult`]，按**实际**形态分四支（`Sync`/`Background`/`Inherited`）。
    fn dispatch<'a>(
        &'a self,
        input: DispatchInput,
        caller: CallerContext,
    ) -> BoxFuture<'a, Result<DispatchResult, AgentCoordinationError>>;

    /// 终止：先 `abort(子会话)` 中断活动 Run，再 `dispose(子会话)` 结算排队输入；
    /// 只能由该子代理的父级调用（`NotOwner`）。
    fn terminate<'a>(
        &'a self,
        caller: &'a CallerContext,
        agent_id: &'a AgentId,
    ) -> BoxFuture<'a, Result<TerminateResult, AgentCoordinationError>>;

    /// 续命：给已停止或运行中的子代理追加消息，按「运行中 > 已停止 > 仅有记录」路由。
    /// `parent_session` 决定台账文件所在的会话目录。
    fn resume_stopped<'a>(
        &'a self,
        parent_session: &'a SessionId,
        agent_id: &'a AgentId,
        message: &'a str,
    ) -> BoxFuture<'a, Result<ResumeResult, AgentCoordinationError>>;

    /// 恢复候选：从进程内派发台账里筛出**状态 `Failed` 且失败类型已知**的记录，给出失败类型与推荐等级。
    /// （`Terminated` 记录可续命，但不是候选。）
    fn query_recovery_candidates<'a>(
        &'a self,
        parent_session: &'a SessionId,
    ) -> BoxFuture<'a, Result<Vec<RecoveryCandidate>, AgentCoordinationError>>;

    /// 批量恢复：对选定的标识逐个走续命链路，单个失败不影响其余。
    fn batch_recover<'a>(
        &'a self,
        parent_session: &'a SessionId,
        agent_ids: &'a [AgentId],
    ) -> BoxFuture<'a, Result<RecoveryPipelineResult, AgentCoordinationError>>;

    /// 单个子代理的结果视图（台账 + 运行时报告 + 子会话转录合成）。
    fn get_subagent_result<'a>(
        &'a self,
        parent_session: &'a SessionId,
        agent_id: &'a AgentId,
    ) -> BoxFuture<'a, Result<SubagentResult, AgentCoordinationError>>;

    /// 批量等待到终态；超时不是错误，返回当时的观察结果。
    fn wait_subagents<'a>(
        &'a self,
        parent_session: &'a SessionId,
        agent_ids: &'a [AgentId],
        timeout: Option<std::time::Duration>,
    ) -> BoxFuture<'a, Result<Vec<SubagentResult>, AgentCoordinationError>>;

    /// 列出一个父会话下的全部子代理任务。
    fn list_subagents<'a>(
        &'a self,
        parent_session: &'a SessionId,
    ) -> BoxFuture<'a, Result<Vec<SubagentTask>, AgentCoordinationError>>;
}
```

> **与设计原稿的差异**：原稿把 `dispatch_sync`/`dispatch_background`/`dispatch_inherited` 当对外方法
> （共 11 个），并且用 `#[async_trait]`。实际交付里**各形态是执行层的 `SubagentExecution` 实现**
> （`SyncExecution`/`BackgroundExecution`/`ForkExecution`；最后一个按计划里的静默开关承载可跟踪与
> 静默两种收场口径），
> 由 `plan.form` 在协调器内部选择，
> 对外只有 `dispatch` 一个入口；trait 用 `BoxFuture` 保证对象安全（裁决 6）。返回类型是
> `AgentCoordinationError`（原稿写作 `AgentCollabError`；现名以契约 crate 为准），标识一律 `core_contracts::AgentId`/`SessionId`。

#### 2.3 关键数据结构

```rust
/// 子代理任务状态（F-SA-08 任务状态）
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum SubagentStatus {
    /// 已创建、尚未开始
    Pending,
    /// 正在执行
    Running,
    /// 正常完成（终态）
    Completed,
    /// 执行失败（终态）
    Failed,
    /// 被用户、父级或回合中止（终态）
    Terminated,
}

/// 子代理执行形态（三态）
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SubagentForm {
    /// 同步子代理：跟随父回合，阻塞，不登记任务
    Sync,
    /// 后台子代理：独立任务，可跨回合，经 `TaskRuntimePort` 登记任务
    Background,
    /// 继承型 fork：继承父上下文，强制后台，默认不隔离，经 `TaskRuntimePort` 登记任务
    InheritFork,
}

/// 派发输入（F-SA-01 创建子代理任务）
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DispatchInput {
    /// 任务描述（用于列表展示和结果通知的简短说明，必填）
    pub description: String,
    /// 任务说明（目标、输入、边界和验收标准，必填）
    pub task_prompt: String,
    /// 代理类型（可选；未指定用通用代理）
    pub agent_type: Option<String>,
    /// 运行方式（可选；`None` 表示由派发层按默认规则决定）。
    ///
    /// 唯一的形态入口：`Sync` / `Background` / `Fork`（可跟踪的继承型 fork）。
    pub run_mode: Option<RunMode>,
    /// 是否静默派发（可选；`None` 与 `Some(false)` 等价，都表示不静默；只对异步形态有效：显式 `Sync`，
    /// 或未给运行方式且定义未声明后台而落成同步的请求按 `silent_requires_async` 拒绝）。
    ///
    /// 静默不改变异步形态，只收窄落盘与可见性：不写 meta、不写派发台账、不登记任务、不发通知、
    /// 不进列表，只留内存派发记录；静默的异步形态因此不依赖任务运行时。
    pub silent: Option<bool>,
    /// 调用方自定义的扩展值（可选；`None` 表示不透传任何扩展）；原样透传给 `agent_runtime` 的 `AgentOptions::extras`。
    pub extra: Option<AgentExtras>,
    /// 隔离方式（可选；当前只支持临时工作区）
    pub isolation: Option<IsolationMode>,
}

/// 父会话视角下的一条子代理任务记录（对外投影）
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SubagentTask {
    /// 提交给运行时的 submission 标识；尚未受理时为 `None`
    pub submission_id: Option<String>,
    /// 子代理标识（= 子会话标识）
    pub agent_id: AgentId,
    /// 父代理标识：**总是**发起这次派发的调用方代理标识，主会话派发也不例外。
    ///
    /// 字段是 `Option` 为了兼容既有载荷与读不到调用方身份的恢复路径，**不要**理解成
    /// "主会话派发时为 `None`"（派发层固定写 `Some(caller.agent_id)`）。
    pub parent_agent_id: Option<AgentId>,
    /// 父会话标识
    pub parent_session_id: SessionId,
    /// 请求的代理类型名；未指定时为 `None`
    pub agent_type: Option<String>,
    /// 任务描述
    pub description: String,
    /// 派发时确定的执行形态
    pub form: SubagentForm,
    /// 当前状态
    pub status: SubagentStatus,
    /// 任务创建时间 / 最后一次状态更新时间 / 进入终态的时间（未终态为 `None`）
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
    pub terminal_at: Option<DateTime<Utc>>,
}

/// 派发结果（三态分支返回）
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "form")]
pub enum DispatchResult {
    /// 同步执行结果
    Sync(SyncResult),
    /// 后台执行结果
    Background(BackgroundResult),
    /// 继承型 fork 结果
    Inherited(InheritedResult),
}

/// 同步执行结果（F-SA-06）
/// 业务投影：content ← RunReport.reply，tool_calls/usage ← RunReport.usage，
/// duration_ms 由执行层计时，agent_id 为子代理 ID（= 子会话 ID），actual_form 说明是否降级同步。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SyncResult {
    /// 最终内容（结果为空时标记"无输出"）
    pub content: Option<String>,
    /// 工具次数
    pub tool_calls: u32,
    /// 时长（毫秒）
    pub duration_ms: u64,
    /// 用量
    pub usage: UsageSummary,
    /// 代理标识
    pub agent_id: AgentId,
    /// 是否实际后台（后台不可用时降级为同步，结果中说明）
    pub actual_form: SubagentForm,
}

/// 后台执行结果（F-SA-07）
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BackgroundResult {
    /// 代理标识
    pub agent_id: AgentId,
    /// 任务描述
    pub description: String,
    /// 任务说明
    pub task_prompt: String,
    /// 输出位置
    pub output_path: PathBuf,
    /// 结果归属
    pub result_owner: ResultOwner,
    /// 关联的任务编号（`TaskRuntimePort::register` 分配）
    pub task_id: TaskId,
}

/// 继承型 fork 结果（F-SA-12）
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct InheritedResult {
    /// 代理标识
    pub agent_id: AgentId,
    /// 关联的任务编号（`TaskRuntimePort::register` 分配）
    pub task_id: TaskId,
    /// 隔离工作区路径（仅派发显式请求隔离时有值；有变更时保留，无变更时清理）
    pub workspace_path: Option<PathBuf>,
    /// 隔离工作区分支信息（与 `workspace_path` 同时有值）
    pub workspace_branch: Option<String>,
}

/// 定义层解析结果（内部类型，**不是**对外契约）：执行层只读它，不回查定义目录。
pub struct ResolvedDefinition {
    /// 定义名（展示与诊断用）
    pub definition_name: String,
    /// 定义给出的系统提示词；执行层原样使用
    pub system_prompt: String,
    /// 配置快照：工具策略、模型、权限模式与 agent.md 的展示字段；派发层会写回实际生效值
    pub presenter: AgentPresenter,
    /// 定义给出的隔离方式；当前只支持临时 git worktree
    pub isolation: Option<IsolationMode>,
    /// 定义是否要求后台执行（与请求的 `run_mode` 一起参与形态判定）
    pub background: bool,
}

/// 恢复候选（**领域类型**，不再从 core-wire 重导出；字段为下划线命名）
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RecoveryCandidate {
    /// 子代理标识（= 子会话标识）
    pub agent_id: AgentId,
    /// 失败类型，决定恢复策略
    pub error_type: RecoveryCandidateErrorType,
    /// 推荐等级
    pub status: RecoveryCandidateStatus,
    /// 失败摘要（无内容时写“无输出”）
    pub summary: String,
}

/// 恢复候选的失败类型（序列化 `snake_case`：`rate_limit`/`api_error`/`no_response_requested`）。
///
/// 注意：`api_error` 在这里是**失败类型取值**，不是候选上的布尔字段——原稿的 `api_error: bool`
/// 已删除（可由 `error_type != NoResponseRequested` 推导，留着就是第二个事实源）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum RecoveryCandidateErrorType {
    RateLimit,
    ApiError,
    NoResponseRequested,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum RecoveryCandidateStatus {
    RecommendedRetry,
    ManualRetry,
}

/// 单个子代理的恢复执行结果（领域类型）
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RecoveryAttempt {
    /// 被恢复的子代理标识
    pub agent_id: AgentId,
    /// 这次恢复是否成功
    pub success: bool,
    /// 失败原因；成功时为 `None`
    pub error: Option<String>,
}

/// 恢复管线结果（领域类型）
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RecoveryPipelineResult {
    /// 每个被受理子代理的恢复结果
    pub attempts: Vec<RecoveryAttempt>,
    /// 未被受理的子代理标识（不在候选中、会话已失效等）
    pub rejected_agent_ids: Vec<AgentId>,
}
```

> **与设计原稿的差异（裁决 1/13）**：原稿把 `RecoveryCandidate`/`RecoveryAttemptResult`/
> `RecoveryStatusEntry`/`RecoveryPipelineResult` 当作 core-wire 的传输形状（camelCase、字段全是 JSON 名、
> 双层可空 `Option<Option<..>>`、带 `statusPayload`）直接重导出。实际交付在契约 crate 里定义**领域类型**，
> 传输形状由 REST 轮次再映射（N1 未落地）；`RecoveryStatusEntry`/`statusPayload` 这两层包装没有被采用。


```rust
/// 子代理结果查询（F-SA-08 任务状态 / 输出文件与查询入口提供分层读取）
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SubagentResult {
    /// 代理标识
    pub agent_id: AgentId,
    /// 任务编号；同步子代理没有任务运行时编号时为 `None`
    pub task_id: Option<TaskId>,
    /// 任务状态（Pending/Running/Completed/Failed/Terminated）
    pub status: SubagentStatus,
    /// 最终内容摘要（按 `RESULT_MAX_CHARS` 截断，保留尾部关键信息）
    pub summary: Option<String>,
    /// 输出位置（`TaskRuntimePort::output_ref` 给出的引用；没有输出文件时为 `None`）
    pub output_path: Option<PathBuf>,
    /// 终态时间戳（未终态时为 None）
    pub terminal_at: Option<DateTime<Utc>>,
    /// 用量
    pub usage: Option<UsageSummary>,
    /// 失败原因类型（失败时携带，用于恢复候选识别）
    pub error_type: Option<String>,
}
```

#### 2.4 元数据存储（落盘端口与它的两个形状）

```rust
// —— 契约 crate：src/subagent/type.rs ——
/// 一条子代理元数据的定位：父会话决定目录，子代理标识决定文件名。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SubagentMetadataLocation {
    /// 父会话标识（元数据落在它的会话目录下的 `subagents/`）
    pub parent_session_id: SessionId,
    /// 子代理标识（= 子会话标识），文件名 `agent-<id>.meta.json`
    pub agent_id: AgentId,
}

/// 一个子代理落盘的元数据；全部字段可选，没有的字段整个键都不出现。
///
/// 字段名是文件格式契约（`camelCase`，父会话用 `parentID`）：
/// `agentType` / `worktreePath` / `nestedAgentDepth` / `description` / `parentID` /
/// `status` / `startTime` / `endTime`。
///
/// 生命周期：派发时写身份与 `startTime`；收场时由结果层读回并补 `status` 与 `endTime`。
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct SubagentMetadata {
    pub agent_type: Option<String>,
    pub worktree_path: Option<PathBuf>,
    pub nested_agent_depth: Option<u32>,
    pub description: Option<String>,
    pub parent_session_id: Option<SessionId>,
    pub status: Option<SubagentStatus>,
    pub start_time: Option<DateTime<Utc>>,
    pub end_time: Option<DateTime<Utc>>,
}

// —— 契约 crate：src/subagent/api.rs ——
/// 元数据存储端口：只做落盘，不参与门控、台账与结果结算。
pub trait SubagentMetadataStore: Send + Sync {
    /// 整体替换式写入（目录不存在时先建 `subagents/`）。
    fn write_metadata<'a>(
        &'a self,
        location: &'a SubagentMetadataLocation,
        metadata: SubagentMetadata,
    ) -> BoxFuture<'a, Result<(), AgentCoordinationError>>;

    /// 读回；没有记录时 `Ok(None)`，正文损坏时 `Meta`（不静默当成"没有"）。
    fn read_metadata<'a>(
        &'a self,
        location: &'a SubagentMetadataLocation,
    ) -> BoxFuture<'a, Result<Option<SubagentMetadata>, AgentCoordinationError>>;
}

// —— 插件 crate：src/subagent/result/metadata.rs ——
/// 元数据存储层的实现：fs 服务 + 会话服务（回答父会话的数据目录）+ 域内取消信号。
pub struct MetadataStoreLayer {
    fs: Arc<FileSystemService>,
    session: Arc<SessionService>,
    signal: CancellationToken,
}
```

> **为什么存储层不在 `SubagentPorts` 里**：协调器不写元数据——首次写入点是"子会话已经建好、
> `run_agent` 还没受理"的那个时刻，只有执行实现各自知道它。因此存储层作为构造参数注入
> `SyncExecution::new` / `BackgroundExecution::new` / `ForkExecution::new`（静默派发不写元数据，
> 执行时按 `plan.is_silent()` 跳过），协调器只按 `plan.form` 选择实现。降级同步（后台不可用）复用
> `SyncExecution`，元数据因此恰好写一次。
>
> **终态回写走结果层**：`ResultLayer` 也持有同一份存储（构造参数第二项），在 `notify_terminal` 与
> `settle_background` 首次写入台账终态时读回文件、补 `status`/`endTime`；重复的终态通知不改台账，
> 也不改写元数据。写入失败只记 WARN，不改写已经成立的终态。


