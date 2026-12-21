//! 团队领域数据类型的定义。
//!
//! 团队档案（[`TeamManifest`]）、成员（[`Member`]）、邮箱（[`MailboxEntry`] /
//! [`MailboxCursor`] / [`StructuredMessage`]）、身份（[`Identity`] /
//! [`MembershipPointer`]）以及端口入出参（`*Request` / `*Result` / `*Report`）都在这里。
//!
//! 序列化取值属于契约：枚举一律 `snake_case`；[`StructuredMessage`] 以 `type` 为标签，
//! [`MemberModel`] 以 `kind` 为标签。时间字段统一用 [`chrono::DateTime<chrono::Utc>`]，
//! 路径字段用 [`std::path::PathBuf`]，游标映射用 [`std::collections::BTreeMap`]（键序
//! 稳定，档案比对不因插入顺序而变）。

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::time::Duration;

use chrono::{DateTime, Utc};
use core_contracts::{AgentId, SessionId};

use subagent_contracts::CallerContext;
use subagent_contracts::ports::TaskId;

/// 成员的后端形态。
///
/// 本期唯一可交付的是 [`TeamBackend::InProcess`]；[`TeamBackend::Tmux`] 与
/// [`TeamBackend::Iterm2`] 是分屏后端的预留取值——分屏需要独立进程、IPC 桥与跨进程
/// 租约，当前不可用。显式请求分屏按
/// [`crate::AgentTeamError::UnsupportedRuntime`] 拒绝，不静默改走进程内。
#[derive(Clone, Copy, Debug, Eq, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TeamBackend {
    /// 进程内：成员是同进程内由代理运行时驱动的实例，本期唯一实现。
    InProcess,
    /// tmux 分屏（后置，未实现）。
    Tmux,
    /// iTerm2 分屏（后置，未实现）。
    Iterm2,
}

/// 团队允许路径上的一项能力。
#[derive(
    Clone, Copy, Debug, Eq, PartialEq, Ord, PartialOrd, serde::Serialize, serde::Deserialize,
)]
#[serde(rename_all = "snake_case")]
pub enum PathCapability {
    /// 读取路径下的文件。
    Read,
    /// 编辑路径下的文件（同时隐含写规则）。
    Edit,
    /// 新建或覆盖路径下的文件。
    Write,
}

/// 团队允许成员访问的一条路径。
///
/// 旧档案里这个位置是纯字符串：读取时按“路径 + Read/Edit/Write 全允许 +
/// `added_by = "unknown"`”兼容；新写入一律用对象。`capabilities` 为空表示不允许任何能力。
#[derive(Clone, Debug, Eq, PartialEq, serde::Serialize)]
pub struct AllowedPath {
    /// 路径原文；相对路径在应用规则时按团队工作目录展开。
    pub path: String,
    /// 允许的能力列表；重复能力按一次处理。
    pub capabilities: Vec<PathCapability>,
    /// 添加这条路径的调用方标识；旧档案记为 `unknown`。
    pub added_by: String,
    /// 添加时间；旧档案或未记录时为 `None`。
    pub added_at: Option<DateTime<Utc>>,
}

/// 旧字符串或新对象两种形状的统一读取。
#[derive(serde::Deserialize)]
#[serde(untagged)]
enum AllowedPathRepr {
    /// 新档案：完整对象。
    Object {
        /// 路径原文。
        path: String,
        /// 允许的能力；缺省为全部能力。
        #[serde(default = "all_path_capabilities")]
        capabilities: Vec<PathCapability>,
        /// 添加者；缺省记为 `unknown`。
        #[serde(default = "unknown_added_by")]
        added_by: String,
        /// 添加时间。
        #[serde(default)]
        added_at: Option<DateTime<Utc>>,
    },
    /// 旧档案：只有路径，按全部能力兼容。
    Legacy(String),
}

impl<'de> serde::Deserialize<'de> for AllowedPath {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        Ok(match AllowedPathRepr::deserialize(deserializer)? {
            AllowedPathRepr::Object {
                path,
                capabilities,
                added_by,
                added_at,
            } => Self {
                path,
                capabilities,
                added_by,
                added_at,
            },
            AllowedPathRepr::Legacy(path) => Self {
                path,
                capabilities: all_path_capabilities(),
                added_by: unknown_added_by(),
                added_at: None,
            },
        })
    }
}

impl From<&str> for AllowedPath {
    /// 旧字符串写法：全部能力且没有审计信息。
    fn from(path: &str) -> Self {
        Self {
            path: path.to_owned(),
            capabilities: all_path_capabilities(),
            added_by: unknown_added_by(),
            added_at: None,
        }
    }
}

impl From<String> for AllowedPath {
    /// 旧字符串写法：全部能力且没有审计信息。
    fn from(path: String) -> Self {
        Self::from(path.as_str())
    }
}

/// 没有显式能力时使用的全允许列表。
fn all_path_capabilities() -> Vec<PathCapability> {
    vec![
        PathCapability::Read,
        PathCapability::Edit,
        PathCapability::Write,
    ]
}

/// 旧档案没有添加者时使用的稳定取值。
fn unknown_added_by() -> String {
    "unknown".to_owned()
}

/// 成员在团队档案里的状态（三态）。
///
/// 这是档案事实源上的成员状态，与任务运行时的执行状态相互独立：成员一轮工作结束
/// 转为 [`MemberStatus::Idle`] 时，它登记的任务仍可能是 `Running`。
#[derive(Clone, Copy, Debug, Eq, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MemberStatus {
    /// 运行中：成员正在执行一轮工作。
    Running,
    /// 空闲：成员没有在跑的工作轮次，等待唤醒或来信。
    Idle,
    /// 已请求关闭：leader 发起了协商关闭，成员尚未答复或尚未收场。
    ShutdownRequested,
}

/// 成员操作（关闭、终止）之后报告的成员状态（四态）。
///
/// 比 [`MemberStatus`] 多一个终态 [`MemberOperationStatus::Terminated`]：协商关闭成功后
/// 成员仍可被唤醒，而强制终止之后成员已收场，两者必须区分。
#[derive(Clone, Copy, Debug, Eq, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MemberOperationStatus {
    /// 运行中：操作没有改变成员状态（例如关闭请求被成员拒绝）。
    Running,
    /// 空闲：操作后成员处于空闲，仍可被唤醒。
    Idle,
    /// 已请求关闭：协商关闭已送达，等待成员收场。
    ShutdownRequested,
    /// 已终止：成员已收场（终态），需要重新派生才能继续协作。
    Terminated,
}

/// 成员在团队里的角色。
#[derive(Clone, Copy, Debug, Eq, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TeamRole {
    /// leader：建队方，主会话自己，不登记为成员任务。
    Leader,
    /// member：被 leader 派生出来的团队成员。
    Member,
}

/// 成员当前的运行阶段，用于存活判定。
///
/// 阶段由运行时信号与内存记录推导，不落心跳文件；[`MemberPhase::Crashed`] 是明确观测到
/// 实例故障后的立即判定，不经过阈值与缓冲。
#[derive(Clone, Copy, Debug, Eq, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MemberPhase {
    /// 已建会话但还没有跑起来。
    Spawning,
    /// 正在等待模型响应（最后一次阶段是模型请求之前）。
    Querying,
    /// 正在执行工具（模型请求之后、本回合结束之前还有工具调用）。
    ToolRunning,
    /// 空闲：没有活动的运行。
    Idle,
    /// 正在终止：已发停止请求、尚未 settle。
    Terminating,
    /// 已崩溃：运行时报告会话错误或实例故障，立即判定。
    Crashed,
}

/// 成员使用的模型选择。
///
/// 以 `kind` 为标签：[`MemberModel::Inherit`] 序列化为 `{"kind":"inherit"}`，
/// [`MemberModel::Specific`] 序列化为 `{"kind":"specific", ...}`，消费方按标签分流，
/// 不要用“是否有 provider 字段”来猜。
#[derive(Clone, Debug, Eq, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum MemberModel {
    /// 继承 leader 的模型选择；成员不单独指定模型。
    Inherit,
    /// 显式指定成员使用的模型。
    Specific {
        /// 模型提供方标识。
        provider: String,
        /// 模型标识。
        model: String,
        /// 推理强度；`None` 表示使用该模型的默认强度。
        reasoning_effort: Option<String>,
    },
}

/// 团队档案里的一个成员。
///
/// 档案是“成员是否在册”的唯一事实源：`member_id` 与 `name` 在团队内唯一，`status`、
/// `updated_at` 与 `task_id` 随派生、唤醒与终止更新，`joined_at` 在成员在册期内不变。
#[derive(Clone, Debug, Eq, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct Member {
    /// 成员标识：档案内的稳定标识，与成员会话标识分开。
    pub member_id: String,
    /// 成员名：团队内唯一，工具与消息都按它定位成员。
    pub name: String,
    /// 成员的代理标识，等于成员会话标识；审批与运行时调用都用它定位实例。
    pub member_agent_id: AgentId,
    /// 成员的代理类型；`None` 表示按通用代理类型执行。
    pub agent_type: Option<String>,
    /// 成员的后端形态；本期恒为 [`TeamBackend::InProcess`]。
    pub backend: TeamBackend,
    /// 成员的工作目录；本期成员与 leader 共用同一目录。
    pub cwd: PathBuf,
    /// 派生时给出的初始任务说明；`None` 表示只派生、不带初始任务。
    pub initial_task: Option<String>,
    /// 成员使用的模型；`None` 表示按默认规则决定（通常等于继承 leader）。
    pub model: Option<MemberModel>,
    /// 成员在界面上的识别色；`None` 表示尚未分配（8 色轮转由实现决定）。
    pub color: Option<String>,
    /// 是否强制成员先出计划、经 leader 批准后再执行。
    pub force_plan: bool,
    /// 成员当前的档案状态。
    pub status: MemberStatus,
    /// 成员会话的权限模式名；`None` 表示沿用 leader 或宿主默认。
    pub permission_mode: Option<String>,
    /// 成员加入团队的时间。
    pub joined_at: DateTime<Utc>,
    /// 档案里这个成员最后一次更新的时间。
    pub updated_at: DateTime<Utc>,
    /// 成员登记的任务编号；任务运行时不可用时为 `None`，不得用 `AgentId` 冒充。
    pub task_id: Option<TaskId>,
    /// 成员进入计划模式前的权限模式名；`None` 表示不在计划模式或已切回。
    ///
    /// 派生时 `force_plan=true` 会先让成员会话进入 `plan`，把请求的权限模式（缺省
    /// `auto`）记在这里；leader 批准计划后切回该模式并清空，拒绝则保持 `plan`。
    #[serde(default)]
    pub pre_plan_mode: Option<String>,
}

/// 一份团队档案。
///
/// 落盘为 `{config_home}/teams/<team_name>/team.json`，是成员名册的唯一事实源。
/// `revision` 在每次写入时递增，写入方按“读到的 revision + 1”原子替换；读取方据它
/// 判断两次观察之间有没有别的写入。
#[derive(Clone, Debug, Eq, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct TeamManifest {
    /// 团队标识：档案的稳定标识，与团队名分开（团队名可规整、可唯一化）。
    pub team_id: String,
    /// 团队名：磁盘目录名与工具入参都用它。
    pub name: String,
    /// 团队描述；`None` 表示没有描述。
    pub description: Option<String>,
    /// 团队创建时间。
    pub created_at: DateTime<Utc>,
    /// 档案最后一次写入的时间。
    pub updated_at: DateTime<Utc>,
    /// leader 的代理标识；leader 是主会话，本身不登记为成员任务。
    pub leader_id: AgentId,
    /// leader 的会话标识；`None` 表示档案里缺这条记录（旧档案或建队未完成）。
    pub leader_session: Option<SessionId>,
    /// 允许成员访问的路径、能力与审计记录；空列表表示不做额外限制。
    pub allowed_paths: Vec<AllowedPath>,
    /// 在界面上隐藏的终端页标识；空列表表示不隐藏。
    pub hidden_terminal_pages: Vec<String>,
    /// 建档时解析的队友默认模型快照；`None` 表示不指定，交给运行时默认。
    ///
    /// 只在建队时读一次配置：之后修改配置不影响已有团队，只影响新建团队。派生成员时
    /// `CreateMemberRequest.model` 优先于它，两者都没有时成员使用 `None`。
    #[serde(default)]
    pub teammate_default_model: Option<MemberModel>,
    /// 建档时定稿的成员运行后端；旧档案缺字段时按进程内兼容读取。
    ///
    /// 后续成员都复用这个值，运行期环境变化不影响已存在的团队。
    #[serde(default)]
    pub teammate_backend: TeamBackend,
    /// 档案版本号；每次写入递增，用作原子替换的冲突校验。
    pub revision: u64,
    /// 成员表；leader 不在其中。
    pub members: Vec<Member>,
}

impl Default for TeamBackend {
    /// 旧档案没有这个字段时的兼容取值：进程内。
    fn default() -> Self {
        Self::InProcess
    }
}

impl Default for Member {
    /// 仅用于结构体字面量的 `..Default::default()`；业务代码必须显式写全部字段。
    fn default() -> Self {
        let now = DateTime::<Utc>::UNIX_EPOCH;
        Self {
            member_id: String::new(),
            name: String::new(),
            member_agent_id: AgentId::from(String::new()),
            agent_type: None,
            backend: TeamBackend::InProcess,
            cwd: PathBuf::new(),
            initial_task: None,
            model: None,
            color: None,
            force_plan: false,
            status: MemberStatus::Idle,
            permission_mode: None,
            joined_at: now,
            updated_at: now,
            task_id: None,
            pre_plan_mode: None,
        }
    }
}

impl Default for TeamManifest {
    /// 仅用于结构体字面量的 `..Default::default()`；业务代码必须显式写全部字段。
    fn default() -> Self {
        let now = DateTime::<Utc>::UNIX_EPOCH;
        Self {
            team_id: String::new(),
            name: String::new(),
            description: None,
            created_at: now,
            updated_at: now,
            leader_id: AgentId::from(String::new()),
            leader_session: None,
            allowed_paths: Vec::new(),
            hidden_terminal_pages: Vec::new(),
            teammate_default_model: None,
            teammate_backend: TeamBackend::InProcess,
            revision: 0,
            members: Vec::new(),
        }
    }
}

/// 团队档案的对外投影。
///
/// 建队、恢复团队上下文与查询都返回它；它不带成员表，成员查询走
/// [`MemberDetail`]。`member_count` 不含 leader。
#[derive(Clone, Debug, Eq, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct TeamInfo {
    /// 团队标识。
    pub team_id: String,
    /// 团队名。
    pub name: String,
    /// 团队描述；`None` 表示没有描述。
    pub description: Option<String>,
    /// leader 的代理标识。
    pub leader_agent_id: AgentId,
    /// leader 的会话标识。
    pub leader_session_id: SessionId,
    /// 成员数量，不含 leader。
    pub member_count: u32,
    /// 档案版本号。
    pub revision: u64,
    /// 团队创建时间。
    pub created_at: DateTime<Utc>,
}

/// 团队列表里的一项摘要。
///
/// 计数只统计成员，不含 leader：`running_count` 与 `idle_count` 是成员状态为
/// [`MemberStatus::Running`] / [`MemberStatus::Idle`] 的数量，两者之和不等于
/// `member_count` 时差额是 [`MemberStatus::ShutdownRequested`] 的成员。
#[derive(Clone, Debug, Eq, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct TeamSummary {
    /// 团队名。
    pub name: String,
    /// 成员数量，不含 leader。
    pub member_count: u32,
    /// 运行中的成员数量。
    pub running_count: u32,
    /// 空闲的成员数量。
    pub idle_count: u32,
}

/// 一个会话的团队身份。
///
/// 由会话标识反查得到：leader 会话得到 [`TeamRole::Leader`]，成员会话得到
/// [`TeamRole::Member`]。身份是只读快照，成员改名或改色后重新解析才能看到新值。
#[derive(Clone, Debug, Eq, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct Identity {
    /// 团队标识。
    pub team_id: String,
    /// 团队名。
    pub team_name: String,
    /// 成员标识；leader 身份下是 leader 的成员位标识。
    pub member_id: String,
    /// 成员名。
    pub member_name: String,
    /// 识别色；`None` 表示尚未分配。
    pub color: Option<String>,
    /// 在团队里的角色。
    pub role: TeamRole,
    /// 该身份的代理标识，等于持有身份的会话标识。
    pub member_agent_id: AgentId,
}

/// 写进 session-meta 的成员归属指针。
///
/// 六个字段是跨进程与跨恢复的只读副本，字段名即契约：键固定为 `team_id`、
/// `team_name`、`member_id`、`member_name`、`color`、`role`，不额外携带其他内容。
/// 成员身份以冻结快照为准，指针只用于运行时反查“这个会话属于哪支团队”。
#[derive(Clone, Debug, Eq, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct MembershipPointer {
    /// 团队标识。
    pub team_id: String,
    /// 团队名。
    pub team_name: String,
    /// 成员标识。
    pub member_id: String,
    /// 成员名。
    pub member_name: String,
    /// 识别色；`None` 表示尚未分配。
    pub color: Option<String>,
    /// 在团队里的角色。
    pub role: TeamRole,
}

/// 收件人视角下某个发送者的已读位置。
#[derive(Clone, Debug, Eq, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct SenderCursor {
    /// 已读到的存储序号：小于等于它的消息都算已读，不重新出现。
    pub last_read_seq: u64,
    /// 这个位置最后一次更新的时间。
    pub read_at: DateTime<Utc>,
}

/// 收件人的邮箱游标：按发送者分别记录已读位置。
///
/// 邮箱按“每个 (发送者, 收件人) 一个文件”分片，所以已读位置也必须按发送者分开存：
/// 用单一偏移记录会让一个发送者的进度顶掉另一个发送者的。
#[derive(Clone, Debug, Eq, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct MailboxCursor {
    /// 游标版本号；每次更新递增，用作并发写入的冲突校验。
    pub revision: u64,
    /// 按发送者名索引的已读位置；键是发送者名，值是该发送者分片的游标。
    pub cursors: BTreeMap<String, SenderCursor>,
}

/// 邮箱里的一条消息。
///
/// `body` 与 `structured` 至少有一个非空：普通消息只带 `body`，协议消息带
/// `structured`（并按需带 `request_id` 与 `expires_at`）。`seq` 在收件人分片内单调
/// 递增，游标按它推进。
#[derive(Clone, Debug, Eq, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct MailboxEntry {
    /// 存储序号：该消息在收件人分片内的位置，游标按它推进。
    pub seq: u64,
    /// 消息标识：跨分片唯一，用于去重与事件关联。
    pub message_id: String,
    /// 发送者名。
    pub sender: String,
    /// 收件人名。
    pub recipient: String,
    /// 纯文本正文；协议消息可以为 `None`。
    pub body: Option<String>,
    /// 结构化协议消息；普通文本消息为 `None`。
    pub structured: Option<StructuredMessage>,
    /// 协议请求标识：关闭、模式切换与任务分派按它匹配答复；其余消息为 `None`。
    pub request_id: Option<String>,
    /// 请求有效期；`None` 表示不过期，过期后按无效答复丢弃。
    pub expires_at: Option<DateTime<Utc>>,
    /// 消息写入时间。
    pub timestamp: DateTime<Utc>,
}

/// 邮件箱里的结构化协议消息。
///
/// 以 `type` 为标签，取值 `idle_report`、`close_request`、`close_rejection`、
/// `task_assignment`、`rule_update`、`mode_set_request`。不在这六类里的内容按非特权
/// 纯文本处理，不做特权动作。
#[derive(Clone, Debug, Eq, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum StructuredMessage {
    /// 空闲汇报：成员结束一轮工作后向 leader 报告结果。
    IdleReport {
        /// 进入空闲的原因。
        reason: IdleReason,
        /// 这一轮工作的完成情况。
        completion: CompletionStatus,
        /// 失败原因；只有失败时才有值。
        failure_reason: Option<String>,
        /// 这一轮对应的任务编号；没有登记任务时为 `None`。
        task_id: Option<TaskId>,
        /// 这一轮工作的简短摘要；没有可总结内容时为 `None`。
        last_turn_summary: Option<String>,
    },
    /// 关闭请求：leader 请求成员协商关闭。
    CloseRequest {
        /// 请求标识：成员答复时按它匹配。
        request_id: String,
        /// 请求有效期；`None` 表示不过期。
        expires_at: Option<DateTime<Utc>>,
    },
    /// 关闭拒绝：成员拒绝关闭请求并说明原因。
    CloseRejection {
        /// 被拒绝的关闭请求标识。
        request_id: String,
        /// 拒绝原因；必须给出，否则 leader 无从得知为何被拒。
        reason: String,
    },
    /// 任务分派：leader 给成员追加一份工作说明。
    TaskAssignment {
        /// 分派标识：成员汇报时按它关联。
        request_id: String,
        /// 任务说明。
        task: String,
    },
    /// 规则更新：把新的团队规则下发给成员。
    RuleUpdate {
        /// 新规则列表；整体替换成员手上的旧规则。
        rules: Vec<String>,
    },
    /// 模式切换请求：请求成员把自己的权限模式切到指定取值。
    ModeSetRequest {
        /// 请求标识：答复时按它匹配。
        request_id: String,
        /// 目标模式名。
        mode: String,
        /// 请求有效期；`None` 表示不过期。
        expires_at: Option<DateTime<Utc>>,
    },
    /// 成员把一次工具权限询问转给 leader。
    PermissionRequest {
        /// 审批请求标识；答复按它匹配。
        request_id: String,
        /// 发起询问的成员名。
        member: String,
        /// 成员识别色。
        color: String,
        /// 工具名。
        tool: String,
        /// 工具的有效入参。
        input: serde_json::Value,
    },
    /// leader 对成员权限询问的答复。
    PermissionResponse {
        /// 被答复的审批请求标识。
        request_id: String,
        /// 答复取值。
        reply: ApprovalReply,
    },
    /// 成员沙箱对非允许主机的访问询问。
    ExecEnvPermissionRequest {
        /// 询问标识；答复按它匹配。
        request_id: String,
        /// 发起询问的成员名。
        member: String,
        /// 被访问的资源（主机或地址）。
        resource: String,
    },
    /// leader 对沙箱网络询问的答复。
    ExecEnvPermissionResponse {
        /// 被答复的询问标识。
        request_id: String,
        /// 是否允许本次访问。
        allowed: bool,
    },
    /// 计划审批请求：成员把计划交给 leader 审批。
    PlanApprovalRequest {
        /// 审批请求标识；答复按它匹配。
        request_id: String,
        /// 提交计划的成员名。
        member: String,
        /// 计划正文。
        plan: String,
    },
    /// leader 对计划的审批结果。
    PlanApprovalResponse {
        /// 被答复的审批请求标识。
        request_id: String,
        /// 批准或拒绝。
        result: PlanApprovalResult,
        /// 拒绝时的反馈；批准时通常为空。
        feedback: Option<String>,
    },
    /// 成员接受关闭请求的批准消息。
    ShutdownApproval {
        /// 被批准的关闭请求标识。
        request_id: String,
    },
}

/// 工具权限询问的答复取值。
#[derive(Clone, Copy, Debug, Eq, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ApprovalReply {
    /// 仅本次允许。
    Allow,
    /// 始终允许并持久化规则。
    Always,
    /// 拒绝。
    Reject,
}

/// 计划审批的结果。
#[derive(Clone, Copy, Debug, Eq, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PlanApprovalResult {
    /// 批准计划。
    Approve,
    /// 拒绝计划。
    Reject,
}

/// 成员进入空闲的原因。
#[derive(Clone, Copy, Debug, Eq, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum IdleReason {
    /// 这一轮工作正常结束。
    TurnFinished,
    /// 被用户、负责人或轮次中止打断。
    Interrupted,
    /// 这一轮执行失败。
    Failed,
    /// 被阻塞：缺少输入、依赖或审批，成员无法继续。
    Blocked,
}

/// 成员退出原因的稳定取值。
///
/// 只追加，不改名：`terminated` 表示被强制终止（含失联与崩溃），`disbanded` 表示团队解散，
/// `normal_exit` 表示成员接受关闭并完成收尾后退出。
#[derive(Clone, Copy, Debug, Eq, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TerminateReason {
    /// 成员接受关闭，收尾后正常退出。
    NormalExit,
    /// 被负责人强制终止，或失联/崩溃后被收场。
    Terminated,
    /// 团队解散导致的级联终止。
    Disbanded,
}

/// 一轮工作的完成情况。
#[derive(Clone, Copy, Debug, Eq, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CompletionStatus {
    /// 已完成。
    Completed,
    /// 执行失败。
    Failed,
    /// 被中止（用户、leader 或回合中止）。
    Stopped,
}

/// 派生成员之后返回的成员视图。
///
/// 它只带定位成员所需的最小字段，不含档案里的模型、权限模式等配置。
#[derive(Clone, Debug, Eq, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct MemberInfo {
    /// 成员标识。
    pub member_id: String,
    /// 团队实际注册的成员名，是规整之后的名字；后续调用必须用它寻址成员，不能再用
    /// 请求里的原始入参。
    pub name: String,
    /// 成员的代理标识，等于成员会话标识。
    pub member_agent_id: AgentId,
    /// 识别色；`None` 表示尚未分配。
    pub color: Option<String>,
    /// 成员登记的任务编号；任务运行时不可用时为 `None`。
    pub task_id: Option<TaskId>,
}

/// 单个成员的详情视图。
///
/// `member` 是档案快照，`status` 是当前观测到的状态（可能比档案新），
/// `running_rounds` 是**当前在途**的运行轮次数：还在后台推进、尚未结算的轮次，不是历史累计的
/// 已完成轮数。实现不维护"跑过几轮"的计数器（裁决 80）。
#[derive(Clone, Debug, Eq, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct MemberDetail {
    /// 成员档案快照。
    pub member: Member,
    /// 当前成员状态。
    pub status: MemberStatus,
    /// 当前在途的运行轮次数（尚未结算的轮次）；不是历史累计的已完成轮数。
    pub running_rounds: u32,
}

/// 建队请求。
///
/// 调用方身份显式给出：`session_id` 是建队会话（leader 会话），`leader_agent_id` 是
/// leader 的代理标识。同一会话至多一支队伍，已有团队时建队失败。
#[derive(Clone, Debug, Eq, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct CreateTeamRequest {
    /// 请求的团队名；实现会先规整，冲突时生成唯一名并返回实际团队名。
    pub name: String,
    /// 团队描述；`None` 表示没有描述。
    pub description: Option<String>,
    /// 建队会话标识，也是 leader 会话。
    pub session_id: SessionId,
    /// leader 的代理标识。
    pub leader_agent_id: AgentId,
    /// 本团队的成员运行模式（`auto` / `in_process` / `tmux` / `iterm2`）。
    ///
    /// `None` 表示按默认值 `auto`。模式在建队时定稿并缓存在会话级团队状态里，后续派生复用；
    /// 非法取值应在进入本请求之前按 `InvalidMode` 拒绝（字段类型已经是契约取值，不存在"未知取值"）。
    #[serde(default)]
    pub teammate_mode: Option<RuntimeLocation>,
    /// 成员可访问的路径与能力；空列表表示不写额外规则。
    ///
    /// 字符串写法等价于“全部能力”；对象写法显式给出 `capabilities`。`added_by` / `added_at`
    /// 由服务端在建队时按调用方覆盖，客户端给值不参与归属判断。
    #[serde(default)]
    pub allowed_paths: Vec<AllowedPath>,
}

/// 派生成员的请求。
///
/// `caller` 是工具执行上下文给出的调用方身份，不是成员自己声明的；归属校验与团队
/// 反查都以它为准。
#[derive(Clone, Debug, Eq, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct CreateMemberRequest {
    /// 目标团队名。
    pub team_name: String,
    /// 请求的成员名；实现会先规整，重名时失败而不是静默改名。
    pub member_name: String,
    /// 成员的初始任务说明。
    pub task_prompt: String,
    /// 成员使用的模型；`None` 表示按默认规则决定。
    pub model: Option<MemberModel>,
    /// 成员的工作目录；`None` 表示与 leader 共用当前目录。
    pub cwd: Option<PathBuf>,
    /// 是否强制成员先出计划、经 leader 批准后再执行。
    pub force_plan: bool,
    /// 成员会话的权限模式名；`None` 表示沿用 leader 或宿主默认。
    pub permission_mode: Option<String>,
    /// 发起派生的调用方上下文。
    pub caller: CallerContext,
}

/// 给团队成员发一条消息的请求。
#[derive(Clone, Debug, Eq, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct SendMessageRequest {
    /// 目标团队名。
    pub team_name: String,
    /// 收件人名；必须在册，否则不写邮箱并返回成员不存在。
    pub recipient_name: String,
    /// 消息正文。
    pub message: String,
    /// 发送者名；`None` 表示按人类用户（`user`）记名。它只决定消息记在谁名下，不能代替身份：
    /// 投递的归属校验看 [`SendMessageRequest::caller`]。
    pub sender_name: Option<String>,
    /// 发起投递的调用方上下文。
    ///
    /// 与 [`CreateMemberRequest::caller`] 同源：工具执行上下文铸造的可信身份。实现据此校验"只有
    /// 本团队的 leader 或成员可以向这支团队投递"；模型给出的 `sender_name` 不能绕过这条校验。
    pub caller: CallerContext,
}

/// 消息投递的结果。
///
/// `success` 只表示邮箱写入已被确认；它不表示收件人已经读过或已经动手。
#[derive(Clone, Debug, Eq, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct SendMessageResult {
    /// 邮箱写入是否已确认送达；`Ok` 路径上恒为 `true`，失败改用结构化错误返回，
    /// 不通过这个字段表达。
    pub success: bool,
    /// 实际收件人名（规整之后的名字）。
    pub recipient_name: String,
}

/// 一条成员模式变更。
#[derive(Clone, Debug, Eq, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct MemberModeChange {
    /// 目标成员名。
    pub member_name: String,
    /// 目标权限模式名。
    pub mode: String,
}

/// 批量切换成员权限模式的请求。
///
/// 批量是“全有或全无”的前置校验：任一同名成员不存在就整批失败，不做部分生效。
#[derive(Clone, Debug, Eq, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct SetMemberModesRequest {
    /// 目标团队名。
    pub team_name: String,
    /// 要应用的变更列表。
    pub changes: Vec<MemberModeChange>,
}

/// 批量切换成员权限模式的结果。
#[derive(Clone, Debug, Eq, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct ModeChangeResult {
    /// 整批是否已生效；`Ok` 路径上恒为 `true`，失败改用结构化错误返回，不通过这个
    /// 字段表达。
    pub success: bool,
    /// 团队名。
    pub team_name: String,
    /// 实际发生变更的成员数；已经是目标模式的不计入。
    pub updated_count: u32,
    /// 实际应用的变更列表，顺序与请求一致。
    pub changes: Vec<MemberModeChange>,
}

/// 一次成员操作（关闭、终止）的结果。
#[derive(Clone, Debug, Eq, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct MemberOperationResult {
    /// 团队名。
    pub team_name: String,
    /// 成员名。
    pub member_name: String,
    /// 操作之后的成员状态。
    pub status: MemberOperationStatus,
}

/// 一个成员的存活观测。
///
/// `alive` 为 `false` 时 `stale_for_ms` 给出超过失联阈值的时长；明确崩溃时它可能是
/// `None`（立即判定，没有可计量的滞后时间）。
#[derive(Clone, Debug, Eq, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct LivenessReport {
    /// 成员名。
    pub member_name: String,
    /// 观测到的运行阶段。
    pub phase: MemberPhase,
    /// 是否仍然存活。
    pub alive: bool,
    /// 超过失联阈值的时长（毫秒）；`None` 表示没有可计量的滞后。
    pub stale_for_ms: Option<u64>,
}

/// 存活判定的分级阈值与缓冲。
///
/// 取值来自设计约定：生成 60s、查询 300s、工具 600s、空闲 60s、退出 30s，超阈值后
/// 再给 30s 缓冲；它是进程内常量，不落盘、不跨进程共享，实现每次判定读同一份快照，
/// 因此不参与序列化（不派生 `Serialize`/`Deserialize`）。
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct HeartbeatThresholds {
    /// `spawning` 阶段的失联阈值。
    pub spawning: Duration,
    /// `querying` 阶段的失联阈值。
    pub querying: Duration,
    /// `tool_running` 阶段的失联阈值。
    pub tool_running: Duration,
    /// `idle` 阶段的失联阈值。
    pub idle: Duration,
    /// `terminating` 阶段的失联阈值。
    pub terminating: Duration,
    /// 超过阈值之后再给的缓冲时间。
    pub grace: Duration,
}

impl Default for HeartbeatThresholds {
    /// 返回设计约定的默认阈值：60s / 300s / 600s / 60s / 30s，缓冲 30s。
    fn default() -> Self {
        Self {
            spawning: Duration::from_secs(60),
            querying: Duration::from_secs(300),
            tool_running: Duration::from_secs(600),
            idle: Duration::from_secs(60),
            terminating: Duration::from_secs(30),
            grace: Duration::from_secs(30),
        }
    }
}

/// 请求的成员运行位置（用户与工具侧的取值）。
///
/// `Auto` 本期恒命中进程内；显式请求分屏的取值按不支持拒绝，并由实现给出安装与前置
/// 说明，绝不静默改走进程内。
#[derive(Clone, Copy, Debug, Eq, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RuntimeLocation {
    /// 由实现按默认规则选择。
    Auto,
    /// 进程内运行。
    InProcess,
    /// tmux 分屏（后置，未实现）。
    Tmux,
    /// iTerm2 分屏（后置，未实现）。
    Iterm2,
}

/// 实际采用的成员运行后端。
///
/// 与 [`RuntimeLocation`] 的区别：这里只描述**解析之后真正采用**的后端，因此不会出现
/// “请求了分屏但后端是进程内”的歧义。分屏后端（[`RuntimeBackend::Tmux`] /
/// [`RuntimeBackend::Iterm2`]）只在宿主配置了成员宿主、且探测通过时出现；不具备能力时
/// 显式请求一律失败（[`crate::AgentTeamError::UnsupportedRuntime`]），`auto`
/// 才允许降级成进程内并记录降级原因。
#[derive(Clone, Copy, Debug, Eq, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RuntimeBackend {
    /// 进程内：成员由同进程的代理运行时驱动。
    InProcess,
    /// tmux 分屏：成员宿主作为独立进程跑在 tmux 终端页里（跨进程）。
    Tmux,
    /// iTerm2 分屏：成员宿主作为独立进程跑在 iTerm2 的分屏里（跨进程，仅 macOS）。
    Iterm2,
}
