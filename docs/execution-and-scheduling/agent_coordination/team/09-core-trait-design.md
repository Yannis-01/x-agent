# Agent协同 · Agent Team 设计：核心 trait 设计与关键数据结构

> 本文是 [Agent协同 · Agent Team（团队）设计](../team.md) 的一部分，包含原设计文档的第 3.1.6.4 节的「2. 核心 trait 设计」。各章内容原样保留，章节编号沿用拆分前的设计文档。

### 2. 核心 trait 设计

#### 2.1 聚合结构（契约服务槽 + 插件侧协调器）

```rust
// —— 契约 crate：crates/core/contracts/agent-coordination-contracts/src/services.rs ——
/// 协同层发布的服务；只持有两个领域端口，不解释端口行为。
pub struct AgentCoordinationService {
    /// 子代理端口（见子代理文档）。
    pub subagent: Arc<dyn Subagent>,
    /// 团队端口。
    pub team: Arc<dyn AgentTeam>,
}

impl cordis_rs::Service for AgentCoordinationService {
    /// 服务槽名：不带预留期的 `.v0` 后缀。
    const NAME: &'static str = "codeagent.agent.coordination";
}

/// 元数据存储的独立服务槽：只读消费方（`session.children`）无需依赖整个协同服务。
pub struct SubagentMetadataService {
    /// 元数据存储端口（见子代理文档 §3.1.6.6 §1.7）。
    pub metadata_store: Arc<dyn SubagentMetadataStore>,
}

impl cordis_rs::Service for SubagentMetadataService {
    const NAME: &'static str = "codeagent.agent.subagent-metadata";
}

// —— 插件 crate：src/team/mod.rs ——
/// 协调器的上游依赖，全部按 trait 注入。
pub struct TeamPorts {
    /// 团队档案层：名册的唯一事实源。
    pub archive: Arc<dyn TeamArchive>,
    /// 成员消息箱：投递成员消息。
    pub mailbox: Arc<dyn Mailbox>,
    /// 身份层：由**成员**会话反查团队身份（投递归属与身份视图；唤醒路径不经过它，裁决 96）。
    pub identity: Arc<dyn IdentityResolver>,
    /// 运行位置适配器：派生成员时解析本期真实可用的后端。
    pub location: Arc<dyn LocationAdapter>,
    /// 成员生命周期层：派生一轮工作、结算与名册状态迁移。
    pub lifecycle: Arc<dyn MemberLifecycle>,
    /// 关闭协调器：协商退出、强制终止与三处收敛。
    pub shutdown: Arc<ShutdownCoordinator>,
    /// 孤儿团队回收器：启动期清理。
    pub sweeper: Arc<OrphanSweeper>,
    /// 上下文附件句柄（可选）：静态段与序列化注册由装配完成，协调器只保留句柄。
    pub attachments: Option<Arc<ContextAttachmentsService>>,
    /// 团队上下文求值端口：把 leader 会话求值成一份名册快照。
    pub team_context: Arc<dyn TeamContextSource>,
    /// 代理运行时服务：成员状态查询与存活巡检。
    pub runtime: Arc<AgentRuntimeService>,
    /// 团队目录布局：解散团队时整目录删除。
    pub paths: TeamPaths,
}

/// 团队协调器：把六层聚合成 [`AgentTeam`] 端口。
///
/// 两种形态共享同一份端口、缓存与色板计数：**无绑定形态**（本类型自己实现端口，调用方身份
/// 来自请求）与**绑定形态**（`with_caller` 返回 `AgentTeamForCaller`，归属校验以绑定身份为准）。
pub struct TeamCoordinator {
    /// 上游依赖。
    ports: TeamPorts,
    /// 名册快照缓存：静态段同步读取它（与 `CoordinatorTeamContext` 共享同一个 `Arc`）。
    cache: Arc<TeamContextCache>,
    /// 团队名 → 下一识别色下标；取色与推进在同一临界区内完成，因此失败的派生也会消耗一个颜色。
    color_index: Mutex<BTreeMap<String, u32>>,
}

// —— 插件 crate：src/team/types.rs ——
/// 团队目录布局：`std::fs` 只允许出现在这里的四个函数里（三处 `ensure_*` + `remove_team_dir`）。
pub struct TeamPaths { /* root: PathBuf */ }

impl TeamPaths {
    pub fn ensure_root(&self) -> std::io::Result<()>;
    pub fn ensure_team_dir(&self, team_name: &str) -> std::io::Result<()>;
    pub fn ensure_mailbox_dir(&self, team_name: &str, recipient: &str) -> std::io::Result<()>;
    /// 第四处 `std::fs`：解散团队时整目录删除。
    pub fn remove_team_dir(&self, team_name: &str) -> std::io::Result<()>;
}

/// 会话级团队状态（进程内、不落盘；进程重启后由档案重新推导）。
pub struct TeamSessionState {
    /// 运行位置是否已降级：显式请求分屏但宿主不支持时置位，同一会话后续请求不再重复尝试。
    pub location_degraded: bool,
    /// 识别色轮转的当前位置；每次派生成员后递增，对固定色板取模。
    pub color_index: u32,
}
```

> **与设计原稿的差异**：原稿的 `TeamService` 把六层端口、会话级 `sessions: Mutex<HashMap<SessionId, TeamSessionState>>`、`ClosureState` 与全部上游 `ServiceRef` 塞进一个结构体，并假定文件存储是可选依赖。实际交付：协调器只持 `TeamPorts` + 名册缓存 + 色板计数；关闭协商的局部状态由 `ShutdownCoordinator` 自己持有；`FileSystemService`/`StorageService` 是 **`inject` 的必需依赖**（缺则 `apply` 失败）——团队持久化是核心能力，可选时团队特性在缺服务时没有退化语义。

#### 2.2 AgentTeam trait（13 个方法，只有一套签名）

```rust
// crates/core/contracts/agent-coordination-contracts/src/team/api.rs
use crate::subagent::BoxFuture;

/// 团队端口：档案、成员派生、消息投递、成员生命周期与查询。
///
/// 入参一律是**请求结构体**（`*Request`）或标识，出参是**领域类型**；签名里不出现
/// `AuthorizedContext`（归属校验由实现按请求里的 `CallerContext`/`session_id` 完成）。
pub trait AgentTeam: Send + Sync {
    /// 建队：一个会话至多一支团队；团队名冲突不报错，实现生成唯一名。
    fn create_team<'a>(&'a self, request: CreateTeamRequest)
        -> BoxFuture<'a, Result<TeamInfo, AgentCoordinationError>>;

    /// 解散：确认成员收场后删除团队目录与档案；仍有活跃成员返回 `MembersStillActive`。
    fn disband_team<'a>(&'a self, team_name: &'a str, session_id: &'a SessionId)
        -> BoxFuture<'a, Result<(), AgentCoordinationError>>;

    /// 派生成员：走普通子代理的派发链路 + 跨轮团队身份；成员的执行形态恒为进程内。
    fn create_member<'a>(&'a self, request: CreateMemberRequest)
        -> BoxFuture<'a, Result<MemberInfo, AgentCoordinationError>>;

    /// 投递消息：只有本团队的 leader 或成员可以投递（否则固定 `Internal`）。
    fn send_message<'a>(&'a self, request: SendMessageRequest)
        -> BoxFuture<'a, Result<SendMessageResult, AgentCoordinationError>>;

    /// 协商关闭：先 CAS 名册置 `ShutdownRequested`，再幂等投递 `close_request`。
    fn shutdown_member<'a>(&'a self, team_name: &'a str, member_name: &'a str)
        -> BoxFuture<'a, Result<MemberOperationResult, AgentCoordinationError>>;

    /// 强制终止：中断当前轮次、结算排队输入、收敛名册（终态 `Terminated`）。
    fn terminate_member<'a>(&'a self, team_name: &'a str, member_name: &'a str)
        -> BoxFuture<'a, Result<MemberOperationResult, AgentCoordinationError>>;

    /// 列出会话可见的团队摘要（计数不含 leader）。
    fn list_teams<'a>(&'a self, session_id: &'a SessionId)
        -> BoxFuture<'a, Result<Vec<TeamSummary>, AgentCoordinationError>>;

    /// 批量切换成员权限模式：全有或全无，已是目标模式的不计入 `updated_count`。
    fn set_member_modes<'a>(&'a self, request: SetMemberModesRequest)
        -> BoxFuture<'a, Result<ModeChangeResult, AgentCoordinationError>>;

    /// 单个成员详情：`running_rounds` 是**当前在飞轮次**，不是历史累计。
    fn get_member_detail<'a>(&'a self, team_name: &'a str, member_name: &'a str)
        -> BoxFuture<'a, Result<MemberDetail, AgentCoordinationError>>;

    /// 按会话反查团队身份；会话不属于任何团队时 `Ok(None)`（不是错误）。
    fn resolve_identity<'a>(&'a self, session_id: &'a SessionId)
        -> BoxFuture<'a, Result<Option<Identity>, AgentCoordinationError>>;

    /// 恢复团队上下文；没有团队时 `Ok(None)`，不做写入、不重建成员会话。
    fn restore_team_context<'a>(&'a self, session_id: &'a SessionId)
        -> BoxFuture<'a, Result<Option<TeamInfo>, AgentCoordinationError>>;

    /// 回收孤儿团队：同时满足四判据才删除，宁可持续残留也不误删。
    fn cleanup_orphan_teams<'a>(&'a self, current_session: &'a SessionId)
        -> BoxFuture<'a, Result<Vec<String>, AgentCoordinationError>>;

    /// 存活观测：只读，不写心跳文件、不因判死而终止成员。
    fn check_heartbeat<'a>(&'a self, team_name: &'a str)
        -> BoxFuture<'a, Result<Vec<LivenessReport>, AgentCoordinationError>>;
}
```

> **归属与降级口径**：`create_member` 的 `caller` 不是该团队 leader → `NotOwner`；`send_message` 的
> `caller` 既不是 leader 也不是在册成员 → 固定 `Internal`（说明文案 `only team members may message this team`）；
> `disband_team` 的 `session_id` 不是 leader 会话 → 固定 `Internal`（`detail = "only the team leader may disband
> the team"`，裁决 93：`NotOwner` 的 `agent_id` 只能点名子代理、表达不了"不是本团队 leader"）。端口**不做隐式降级**：团队特性关闭 →
> `FeatureDisabled`，显式请求分屏 → `UnsupportedRuntime`；任务运行时不可用**不是**错误（成员照常运行，
> 只是不登记任务、`MemberInfo::task_id` 为 `None`）。标识类型统一 `core_contracts::AgentId`/`SessionId`，
> 错误统一 `AgentCoordinationError`（`#[non_exhaustive]`，`code()` 是稳定错误码）。

> **成员状态与 Task 状态相互独立**：`TeamManifest.members[].status` 只暴露 `running`、`idle`、`shutdown_requested` 三值；任务侧状态是 `Running → Completed | Failed | Stopped`（`Stalled` 仅后台化工具使用，成员不使用）。成员**每一轮**登记一条任务：一个工作轮次结束（run settle）时本轮任务按终态结算、成员进入 `idle`；反过来 Task 已终态也不代表成员已退出（下一轮是新的登记），任务运行时不可用时两者各自独立推进、`task_id` 为 `None`。

#### 2.3 关键数据结构

```rust
// 以下类型全部来自 crates/core/contracts/agent-coordination-contracts/src/team/type.rs。
/// 成员身份（`resolve_identity` 的返回值；只读快照，改名/改色后要重新解析）。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Identity {
    /// 团队标识
    pub team_id: String,
    /// 团队名
    pub team_name: String,
    /// 成员标识（leader 身份下是 leader 的成员位标识）
    pub member_id: String,
    /// 成员名
    pub member_name: String,
    /// 识别色；`None` 表示尚未分配
    pub color: Option<String>,
    /// 在团队里的角色（序列化 `leader`/`member`）
    pub role: TeamRole,
    /// 该身份的代理标识，等于持有身份的会话标识
    pub member_agent_id: AgentId,
}

/// 团队内角色
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TeamRole {
    /// 团队负责人
    Leader,
    /// 普通成员
    Member,
}

/// 派生成员之后返回的成员视图（只带定位成员所需的最小字段）。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MemberInfo {
    /// 成员标识
    pub member_id: String,
    /// 团队实际注册的成员名（规整之后的名字，后续调用必须用它）
    pub name: String,
    /// 成员的代理标识，等于成员会话标识
    pub member_agent_id: AgentId,
    /// 识别色；`None` 表示尚未分配
    pub color: Option<String>,
    /// 成员登记的任务编号；任务运行时不可用时为 `None`
    pub task_id: Option<TaskId>,
}

/// 单个成员的详情视图。
///
/// `running_rounds` 是**当前在途**的运行轮次数（还在后台推进、尚未结算），不是历史累计的
/// 已完成轮数——实现不维护"跑过几轮"的计数器（裁决 80）。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MemberDetail {
    /// 成员档案快照
    pub member: Member,
    /// 当前观测到的成员状态
    pub status: MemberStatus,
    /// 当前在途的运行轮次数（尚未结算）
    pub running_rounds: u32,
}

/// `send_message` 入参。
///
/// 归属校验看 `caller`（工具执行上下文铸造的可信身份），模型给的 `sender_name` 不能绕过。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SendMessageRequest {
    /// 目标团队名
    pub team_name: String,
    /// 收件人名；必须在册，否则不写邮箱并返回 `MemberNotFound`
    pub recipient_name: String,
    /// 消息正文
    pub message: String,
    /// 发送者名；`None` 表示按人类用户（`user`）记名
    pub sender_name: Option<String>,
    /// 发起投递的调用方上下文
    pub caller: CallerContext,
}

/// `send_message` 出参：`success` 只表示邮箱写入已确认，不表示收件人读过。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SendMessageResult {
    /// 邮箱写入是否已确认送达（`Ok` 路径恒为 `true`）
    pub success: bool,
    /// 实际收件人名（规整之后）
    pub recipient_name: String,
}

/// 单个成员的权限模式变更项。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MemberModeChange {
    /// 目标成员名
    pub member_name: String,
    /// 目标权限模式名
    pub mode: String,
}

/// `set_member_modes` 出参（全有或全无；已是目标模式的不计入 `updated_count`）。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ModeChangeResult {
    /// 整批是否已生效
    pub success: bool,
    /// 团队名
    pub team_name: String,
    /// 实际发生变更的成员数
    pub updated_count: u32,
    /// 实际应用的变更列表，顺序与请求一致
    pub changes: Vec<MemberModeChange>,
}

/// `shutdown_member` / `terminate_member` 出参。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MemberOperationResult {
    /// 团队名
    pub team_name: String,
    /// 成员名
    pub member_name: String,
    /// 操作之后的成员状态（四值）
    pub status: MemberOperationStatus,
}

/// 成员操作（关闭、终止）之后报告的成员状态（**四态**）。
///
/// 比 [`MemberStatus`] 多一个终态 `Terminated`：协商关闭成功后成员仍可被唤醒，而强制终止
/// 之后成员已收场，两者必须区分。
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MemberOperationStatus {
    /// 运行中：操作没有改变成员状态（例如关闭请求被拒绝）
    Running,
    /// 空闲：操作后成员处于空闲，仍可被唤醒
    Idle,
    /// 已请求关闭：协商关闭已送达，等待成员收场
    ShutdownRequested,
    /// 已终止：成员已收场（终态），需要重新派生才能继续协作
    Terminated,
}

/// 团队档案（磁盘事实源；`{config_home}/teams/<team_name>/team.json`）。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TeamManifest {
    /// 团队标识（档案的稳定标识，与团队名分开）
    pub team_id: String,
    /// 团队名（磁盘目录名与工具入参都用它）
    pub name: String,
    /// 团队描述
    pub description: Option<String>,
    /// 团队创建时间
    pub created_at: DateTime<Utc>,
    /// 档案最后一次写入的时间
    pub updated_at: DateTime<Utc>,
    /// leader 的代理标识（leader 是主会话，本身不登记为成员任务）
    pub leader_id: AgentId,
    /// leader 的会话标识；`None` 表示档案里缺这条记录（旧档案或建队未完成）
    pub leader_session: Option<SessionId>,
    /// 允许成员访问的路径白名单
    pub allowed_paths: Vec<String>,
    /// 在界面上隐藏的终端页标识（**TUI 语义，插件只存不解释**）
    pub hidden_terminal_pages: Vec<String>,
    /// 档案版本号；每次写入递增，用作原子替换的冲突校验
    pub revision: u64,
    /// 成员表；leader 不在其中
    pub members: Vec<Member>,
}

/// 团队档案里的一个成员（档案是"成员是否在册"的唯一事实源）。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Member {
    /// 成员标识：档案内的稳定标识，与成员会话标识分开
    pub member_id: String,
    /// 成员名：团队内唯一
    pub name: String,
    /// 成员的代理标识，等于成员会话标识
    pub member_agent_id: AgentId,
    /// 成员的代理类型；`None` 表示按通用代理类型执行
    pub agent_type: Option<String>,
    /// 成员的后端形态；本期恒为 `InProcess`
    pub backend: TeamBackend,
    /// 成员的工作目录；本期成员与 leader 共用同一目录
    pub cwd: PathBuf,
    /// 派生时给出的初始任务说明
    pub initial_task: Option<String>,
    /// 成员使用的模型；`None` 表示按默认规则决定
    pub model: Option<MemberModel>,
    /// 识别色；`None` 表示尚未分配
    pub color: Option<String>,
    /// 是否强制成员先出计划、经 leader 批准后再执行
    pub force_plan: bool,
    /// 成员当前的档案状态
    pub status: MemberStatus,
    /// 成员会话的权限模式名
    pub permission_mode: Option<String>,
    /// 成员加入团队的时间
    pub joined_at: DateTime<Utc>,
    /// 档案里这个成员最后一次更新的时间
    pub updated_at: DateTime<Utc>,
    /// 成员登记的任务编号；任务运行时不可用时为 `None`
    pub task_id: Option<TaskId>,
}

/// 成员使用的模型（以 `kind` 为标签：`inherit` / `specific`）。
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum MemberModel {
    /// 继承 leader 的模型选择
    Inherit,
    /// 显式指定成员使用的模型
    Specific {
        /// 模型提供方标识
        provider: String,
        /// 模型标识
        model: String,
        /// 推理强度；`None` 表示使用默认强度
        reasoning_effort: Option<String>,
    },
}

/// 成员运行后端（本期只有同进程；分屏后置）。
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TeamBackend {
    /// 同进程（本期唯一实现形态）
    InProcess,
    /// tmux 分屏（⛔ 后置，无实现）
    Tmux,
    /// iTerm2 分屏（⛔ 后置，无实现）
    Iterm2,
}

/// 成员档案状态三值（与 Task 执行状态相互独立）。
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MemberStatus {
    /// 运行中
    Running,
    /// 空闲
    Idle,
    /// 已请求关闭
    ShutdownRequested,
}

/// 成员消息箱的结构化协议消息（以 `type` 为标签，6 类）。
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum StructuredMessage {
    /// 成员一轮工作结束后的空闲汇报
    IdleReport {
        reason: IdleReason,
        completion: CompletionStatus,
        failure_reason: Option<String>,
        task_id: Option<TaskId>,
        last_turn_summary: Option<String>,
    },
    /// leader 请求成员协商关闭
    CloseRequest {
        request_id: String,
        expires_at: Option<DateTime<Utc>>,
    },
    /// 成员拒绝关闭并说明原因
    CloseRejection {
        request_id: String,
        reason: String,
    },
    /// leader 派发新任务
    TaskAssignment {
        request_id: String,
        task: String,
    },
    /// 规则更新（整体替换成员手上的旧规则）
    RuleUpdate { rules: Vec<String> },
    /// 请求切换成员权限模式
    ModeSetRequest {
        request_id: String,
        mode: String,
        expires_at: Option<DateTime<Utc>>,
    },
}

/// 存活判定的分级阈值与缓冲（进程内常量，不落盘、不序列化）。
#[derive(Debug, Clone)]
pub struct HeartbeatThresholds {
    /// `Spawning` 阶段：60s
    pub spawning: Duration,
    /// `Querying` 阶段：300s
    pub querying: Duration,
    /// `ToolRunning` 阶段：600s
    pub tool_running: Duration,
    /// `Idle` 阶段：60s
    pub idle: Duration,
    /// `Terminating` 阶段：30s
    pub terminating: Duration,
    /// 超过阈值之后再给的缓冲
    pub grace: Duration,
}
```

> **与设计原稿的差异**：原稿的 `Identity` 带 `task_id`、`MemberInfo.member_id` 是 newtype、`Member` 带
> `page_id`/`worktree`/`subscription`、`MemberOperationResult.status` 是 `MemberStatus`（三值）、
> `SendMessageInput` 没有 `caller`、`ModeChangeResult.updated_count` 是 `f64`。实际交付按契约 crate 对齐：
> 标识统一 `String`、`Member` 只保留档案字段、成员操作状态是**四值** `MemberOperationStatus`（含 `Terminated`）、
> `SendMessageRequest` 带 `caller`、`updated_count` 是 `u32`。

**权限模式（不从本 crate 定义）**：`PermissionMode` 直接复用 `context-management-contracts::PermissionMode`（serde camelCase），本 crate 只 `pub use` 再导出，不自建枚举：

| 变体 | 模式 id | 对 `Ask` 的处理 |
|---|---|---|
| `Default` | `default` | 保持 `Ask`，走审批 |
| `Plan` | `plan` | 只读放行、写拒绝 |
| `AcceptEdits` | `acceptEdits` | 工作目录内非只读放行 |
| `BypassPermissions` | `bypassPermissions` | 放行（受 `CODEAGENT_DISABLE_BYPASS_PERMISSIONS_MODE` 约束） |
| `DontAsk` | `dontAsk` | 拒绝 |
| `Auto` | `auto` | 走分类器（`AutoClassify::{Allow, Deny, Ask}`） |

**成员身份的落点**：成员身份不是"优先级链"，而是三处事实的组合——① `AgentOptions.extras` 的四个键构成**冻结快照**，参与实例复用逐字段比较，因此改身份必须 `dispose` 后重建；② session-meta 指针 `(plugin_name="codeagent.team", name="membership")`，随会话转录恢复、跨进程可读（写要求会话 Active）；③ 团队档案 `team.json` 作为名册与兜底反查。四键为 `codeagent.team.name`、`codeagent.team.member`、`codeagent.team.color`、`codeagent.team.role`；`agent_type = "teammate"`、`source = "team"`。

**写序与校验（B12）**：`IdentityResolver` 的写路径是"**先写档案、后绑指针**"——先 `TeamArchive::save` 落成员的档案行（含 `leader_session`），成功后再 `SessionMetaService::set_session_meta` 绑六键指针；`unbind` 幂等（键不存在也返回 `Ok(())`）。反查侧三条硬约束：

1. **旧档案 fail-closed**：`TeamManifest.leader_session == None` 时无法确证 leader 身份 → 返回 `Internal`（说明 `membership points at an unknown team member`），**不**猜一个身份；
2. **`team_id` 必须与档案一致**：指针里的 `team_id` 与按 `team_name` 读到的档案不符 → `Internal`（同样 fail-closed）；
3. **指针是唯一入口**：没有指针的会话（普通会话、继承型 fork）不是团队成员，即使档案里存在同名成员也不算。

`Identity.member_agent_id` 在 leader 身份下取 `TeamManifest.leader_id`（leader 的**代理**标识），不是 leader 会话标识——两者不相等。

**执行生命周期与工作轮次**：一个成员的执行生命周期（从创建到退出）= 多个工作轮次；每个工作轮次 = 一次 `run_agent` + `wait_submission`。run settle 后成员档案进入 `idle`（实例保留、Task 可能仍在 `Running`）；唤醒 = 对同一会话再次 `run_agent`（`AgentOptions` 逐字段一致，否则 `AgentError::AgentOptionsConflict`）；插话 = `run_agent(steer = Some(true))`，在下一轮 `TurnStart` 的 `context/attachments` waterfall 以 `AttachmentType::Steer` 注入。

**成员空闲处理顺序**（投递由团队侧选择下一条消息；Runtime 队列是 FIFO、无优先级）：

```text
用户插话 → 整体终止 → 成员终止 → 退出请求 → 计划审批结论 → 未读来信（leader 优先，同优先级按顺序）
        → 自主领取任务 → 等待
```

**结构化消息的收敛（13 类 → 6 类）**：原方案 13 类协议消息里，凡是已有专属服务的都改为走服务，不再进消息箱：

| 原协议消息 | v2 归位 |
|---|---|
| `PermissionRequest` / `PermissionResponse` | 交出：`PermissionApprovalService` 的 `CreateAskRequest` + `permission.asked/replied/timeout` 事件 + `POST /api/v{1,2}/permission/{requestID}/reply` |
| `SandboxPermissionRequest` / `SandboxPermissionResponse` | ⛔ 待落地：`team.sandbox.permission.request/response` 事件已定义但无发射方，也无服务承载 |
| `PlanApprovalRequest` / `PlanApprovalResponse` | ⛔ 待落地：`team.plan_approval_request/response` 仅由 leader 审批，当前无服务承载 |
| `ExecEnvPermissionRequest` / `ExecEnvPermissionResponse` | ⛔ 待落地：无服务承载 |
| `ShutdownApproval` | 并入 `CloseRequest` / `CloseRejection`，不再单独存在 |
| `RuleUpdate` / `ModeSetRequest` | 保留为结构化消息；模式变更的实际生效调用 `SessionPermissionModeSwitchService::set_session_permission_mode` |
| `IdleReport` / `TaskAssignment` / `CloseRequest` / `CloseRejection` | 保留（必须交给模型判断） |

审批与退出答复按 `(request_id, 发送者, 目标, 有效期)` 匹配，**首个有效答复生效**；未知类别按非特权纯文本处理。

