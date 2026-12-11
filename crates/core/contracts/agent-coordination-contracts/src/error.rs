//! agent_coordination 对外统一的结构化错误。
//!
//! 协同层的每一层（定义、门控、执行、结果、恢复、团队档案、邮箱、身份、生命周期、
//! 审批）都返回同一个 [`AgentCoordinationError`]，聚合层不必为每层定义薄错误再做
//! 映射。变体按“哪件事失败了”划分，`Display` 只写人能读的说明，不包含文件内容或
//! 提示词。
//!
//! `detail` 字段是唯一的例外：它保留上游原文，**可能含本机绝对路径**。它只留在
//! 进程内（错误对象本身），既不进工具载荷，也不进 SSE 正文与日志属性——需要跨出
//! 进程的地方一律用 [`AgentCoordinationError::code`] 给出的稳定错误码。
//!
//! [`AgentCoordinationError::code`] 给出 `snake_case` 的稳定错误码，供工具错误载荷
//! 使用。错误码是契约的一部分：实现调整时不得改动已有变体的码。

/// 协同层所有可能失败的原因。
///
/// 枚举标记为 `#[non_exhaustive]`：后续补齐上游降级路径时可能新增变体，消费方必须
/// 写通配分支。
#[derive(Clone, Debug, Eq, PartialEq, thiserror::Error)]
#[non_exhaustive]
pub enum AgentCoordinationError {
    /// 必填字段缺失，例如工具入参没有给出 `prompt`；`field` 是字段名。
    #[error("the required field {field} is missing")]
    MissingField {
        /// 缺失的字段名。
        field: String,
    },

    /// 目录里没有这个代理类型；`agent_type` 是请求的类型名。
    #[error("agent type {agent_type} was not found")]
    AgentTypeNotFound {
        /// 请求的代理类型名。
        agent_type: String,
    },

    /// 这个代理类型不允许作为子代理使用（例如 `mode` 为 `primary`）。
    #[error("agent type {agent_type} is not usable as a subagent")]
    AgentModeNotSubagent {
        /// 被拒绝的代理类型名。
        agent_type: String,
    },

    /// 子代理定义目录当前读不出来；`detail` 是上游给出的原因。
    #[error("subagent catalogue is unavailable: {detail}")]
    CatalogueUnavailable {
        /// 目录不可用的原因。
        detail: String,
    },

    /// 嵌套深度超过上限；`depth` 是请求的深度，`limit` 是允许的最大深度。
    #[error("nested agent depth {depth} exceeds the limit {limit}")]
    NestedDepthExceeded {
        /// 请求的嵌套深度。
        depth: u32,
        /// 允许的最大嵌套深度。
        limit: u32,
    },

    /// 同一父会话下并发运行的子代理超过上限；`running` 是当前数量，`limit` 是上限。
    #[error("{running} running subagents exceed the limit {limit}")]
    ConcurrencyExceeded {
        /// 当前并发运行的子代理数量。
        running: u32,
        /// 允许的并发上限。
        limit: u32,
    },

    /// 嵌套调用只能同步派发，不得请求后台或继承型。
    #[error("nested agents may only dispatch synchronously")]
    NestedAsyncSubagentNotAllowed,

    /// 本宿主无法提供后台执行（任务运行时不可用，或继承型所需的会话分叉不可用）。
    #[error("background execution is unavailable in this host")]
    BackgroundUnavailable,

    /// 继承型子代理要求交互式会话，当前会话不满足。
    #[error("inherited subagents require an interactive session")]
    InheritForkNotInteractive,

    /// 本宿主还没有一次性 fork 的执行能力（`ephemeral`）。
    ///
    /// 一次性 fork 要求「不建会话、不写转录、不登记任务、不写台账」，宿主当前给不出
    /// 不落盘的会话分叉。这里是**能力缺口**而不是本次操作失败：调用方据此知道换宿主或
    /// 换形态才有意义。置位时明确拒绝，不静默降级成继承型。
    #[error("ephemeral forks are not supported in this host")]
    EphemeralUnsupported,

    /// 会话不存在；`session_id` 是请求的会话标识。
    #[error("session {session_id} was not found")]
    SessionNotFound {
        /// 请求的会话标识。
        session_id: String,
    },

    /// 子代理不存在；`agent_id` 是请求的子代理标识。
    #[error("agent {agent_id} was not found")]
    AgentNotFound {
        /// 请求的子代理标识。
        agent_id: String,
    },

    /// 进程内派发台账里没有这个子代理的记录，通常发生在进程重启之后。
    #[error("the dispatch record of {agent_id} is gone")]
    SessionRecordMissing {
        /// 缺少记录的子代理标识。
        agent_id: String,
    },

    /// 调用方不是该子代理的父级，终止等操作被拒绝；子代理不受影响继续运行。
    #[error("agent {agent_id} does not belong to this caller")]
    NotOwner {
        /// 调用方试图操作、但归属他人的子代理标识。
        agent_id: String,
    },

    /// 团队不存在；`team_name` 是请求的团队名。
    #[error("team {team_name} was not found")]
    TeamNotFound {
        /// 请求的团队名。
        team_name: String,
    },

    /// 该会话已经有一支团队：一个会话至多一支团队。
    ///
    /// 只有“这个会话已经建过团队”才用这个变体；团队名与既有档案冲突不算错误，实现会
    /// 生成唯一名并在返回值里给出实际团队名。`team_name` 是既有团队的名字。
    #[error("team {team_name} already exists")]
    TeamExists {
        /// 该会话既有团队的名字。
        team_name: String,
    },

    /// 解散团队时仍有活跃成员：先让成员收场再解散，删除不可恢复。
    ///
    /// `team_name` 是被解散的团队名，`active_members` 是仍未收场的成员名。调用方据此
    /// 提示用户逐个关闭或终止成员，而不是重试解散。
    #[error("team {team_name} still has active members: {active_members:?}")]
    MembersStillActive {
        /// 被解散的团队名。
        team_name: String,
        /// 仍未收场的成员名。
        active_members: Vec<String>,
    },

    /// 团队里没有该成员。
    #[error("member {member_name} of team {team_name} was not found")]
    MemberNotFound {
        /// 成员所属的团队名。
        team_name: String,
        /// 请求的成员名。
        member_name: String,
    },

    /// 团队里已有同名成员。
    #[error("member {member_name} already exists")]
    MemberExists {
        /// 冲突的成员名。
        member_name: String,
    },

    /// 团队特性被特性开关关闭，相关工具未注册，建队与派生一律失败。
    #[error("the team feature is disabled")]
    FeatureDisabled,

    /// 团队档案的读写失败；`detail` 是上游给出的原因。
    #[error("the team archive failed: {detail}")]
    Archive {
        /// 档案操作失败的原因。
        detail: String,
    },

    /// 团队档案存在但内容损坏，无法解析。
    #[error("the archive of team {team_name} is corrupt")]
    ArchiveCorrupt {
        /// 档案损坏的团队名。
        team_name: String,
    },

    /// 邮箱写入没有确认送达（例如版本冲突重试后仍失败）；消息不落盘，由调用方决定是否重发。
    #[error("the mailbox write failed: {detail}")]
    MailboxWriteFailed {
        /// 写入失败的原因。
        detail: String,
    },

    /// 邮箱读取失败；`detail` 是上游给出的原因。
    #[error("the mailbox read failed: {detail}")]
    MailboxRead {
        /// 读取失败的原因。
        detail: String,
    },

    /// 请求的模式不被接受；`mode` 是请求的模式名。
    #[error("the mode {mode} is not supported")]
    InvalidMode {
        /// 请求的模式名。
        mode: String,
    },

    /// 请求的运行位置不被本宿主支持（例如 `tmux`、`iterm2` 分屏）。
    #[error("runtime location {location} is not supported")]
    UnsupportedRuntime {
        /// 请求的运行位置名。
        location: String,
    },

    /// 会话元数据读写失败；`detail` 是上游给出的原因。
    #[error("the session metadata operation failed: {detail}")]
    Meta {
        /// 元数据操作失败的原因。
        ///
        /// 上游原文原样保留，可能含本机路径：只用于进程内诊断，不得进入工具载荷、SSE 正文或日志属性。
        detail: String,
    },

    /// 代理运行时调用失败；`detail` 是上游给出的原因。
    #[error("the agent runtime call failed: {detail}")]
    Runtime {
        /// 运行时调用失败的原因。
        ///
        /// 上游原文原样保留，可能含本机路径：只用于进程内诊断，不得进入工具载荷、SSE 正文或日志属性。
        detail: String,
    },

    /// 任务运行时调用失败；`detail` 是上游给出的原因。
    #[error("the task operation failed: {detail}")]
    Task {
        /// 任务操作失败的原因。
        ///
        /// 上游原文原样保留，可能含本机路径：只用于进程内诊断，不得进入工具载荷、SSE 正文或日志属性。
        detail: String,
    },

    /// 模型角色别名（`smallModel`/`mainModel`/`deepModel`/`vlModel`）解析不出可用模型；
    /// 显式失败，不静默换成别的模型。
    #[error("model alias {alias} could not be resolved: {detail}")]
    ModelAliasUnresolved {
        /// 请求的模型角色别名。
        alias: String,
        /// 选模服务给出的原因。
        ///
        /// 上游原文原样保留，可能含本机路径：只用于进程内诊断，不得进入工具载荷、SSE 正文或日志属性。
        detail: String,
    },

    /// 审批服务缺席，无法回填审批身份或回复询问。
    #[error("the approval service is unavailable")]
    ApprovalUnavailable,

    /// 操作被取消，通常是代次退出或调用方主动中止。
    #[error("the operation was cancelled")]
    Cancelled,

    /// 协同层内部状态不一致，兜底用；`detail` 说明哪里不符预期。
    #[error("the coordination layer failed: {detail}")]
    Internal {
        /// 内部失败的具体说明。
        ///
        /// 原文原样保留，可能含本机路径：只用于进程内诊断，不得进入工具载荷、SSE 正文或日志属性。
        detail: String,
    },
}

impl AgentCoordinationError {
    /// 返回这个错误的稳定 `snake_case` 错误码。
    ///
    /// 错误码供工具错误载荷（`ToolBodyOutput::Denied { code }`）和上层判断使用，因此
    /// 与 `Display` 文案解耦：文案可以改，码不行。`#[non_exhaustive]` 保证新增变体
    /// 时这里会先编译失败，提醒补码。
    pub fn code(&self) -> &'static str {
        match self {
            Self::MissingField { .. } => "missing_field",
            Self::AgentTypeNotFound { .. } => "agent_type_not_found",
            Self::AgentModeNotSubagent { .. } => "agent_mode_not_subagent",
            Self::CatalogueUnavailable { .. } => "catalogue_unavailable",
            Self::NestedDepthExceeded { .. } => "nested_depth_exceeded",
            Self::ConcurrencyExceeded { .. } => "concurrency_exceeded",
            Self::NestedAsyncSubagentNotAllowed => "nested_async_subagent_not_allowed",
            Self::BackgroundUnavailable => "background_unavailable",
            Self::InheritForkNotInteractive => "inherit_fork_not_interactive",
            Self::EphemeralUnsupported => "ephemeral_unsupported",
            Self::SessionNotFound { .. } => "session_not_found",
            Self::AgentNotFound { .. } => "agent_not_found",
            Self::SessionRecordMissing { .. } => "session_record_missing",
            Self::NotOwner { .. } => "not_owner",
            Self::TeamNotFound { .. } => "team_not_found",
            Self::TeamExists { .. } => "team_exists",
            Self::MembersStillActive { .. } => "members_still_active",
            Self::MemberNotFound { .. } => "member_not_found",
            Self::MemberExists { .. } => "member_exists",
            Self::FeatureDisabled => "feature_disabled",
            Self::Archive { .. } => "archive",
            Self::ArchiveCorrupt { .. } => "archive_corrupt",
            Self::MailboxWriteFailed { .. } => "mailbox_write_failed",
            Self::MailboxRead { .. } => "mailbox_read",
            Self::InvalidMode { .. } => "invalid_mode",
            Self::UnsupportedRuntime { .. } => "unsupported_runtime",
            Self::Meta { .. } => "meta",
            Self::Runtime { .. } => "runtime",
            Self::Task { .. } => "task",
            Self::ModelAliasUnresolved { .. } => "model_alias_unresolved",
            Self::ApprovalUnavailable => "approval_unavailable",
            Self::Cancelled => "cancelled",
            Self::Internal { .. } => "internal",
        }
    }
}
