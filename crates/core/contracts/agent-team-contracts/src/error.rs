//! agent_team 插件对外统一的结构化错误。
//!
//! 团队链路的每一层（档案、邮箱、身份、生命周期、关闭、审批、回收）都返回同一个
//! [`AgentTeamError`]，聚合层不必为每层定义薄错误再做映射。变体按“哪件事失败了”
//! 划分，`Display` 只写人能读的说明，不包含文件内容或提示词。
//!
//! `detail` 字段是唯一的例外：它保留上游原文，**可能含本机绝对路径**。它只留在
//! 进程内（错误对象本身），既不进工具载荷，也不进 SSE 正文与日志属性——需要跨出
//! 进程的地方一律用 [`AgentTeamError::code`] 给出的稳定错误码。
//!
//! [`AgentTeamError::code`] 给出 `snake_case` 的稳定错误码，供工具错误载荷
//! 使用。错误码是契约的一部分：实现调整时不得改动已有变体的码。
//!
//! 拆分备注（2026-12-16）：`FeatureDisabled` 保留在枚举里，但工具层不再发射它——
//! 团队工具关闭时的形态是「不注册」，不是「注册后拒绝」；REST 路径现状不受开关
//! 门控，变体留给未来门控扩展与兼容匹配。

/// 团队链路所有可能失败的原因。
///
/// 枚举标记为 `#[non_exhaustive]`：后续补齐上游降级路径时可能新增变体，消费方必须
/// 写通配分支。
#[derive(Clone, Debug, Eq, PartialEq, thiserror::Error)]
#[non_exhaustive]
pub enum AgentTeamError {
    /// 必填字段缺失，例如建队请求没有给出团队名；`field` 是字段名。
    #[error("the required field {field} is missing")]
    MissingField {
        /// 缺失的字段名。
        field: String,
    },

    /// 调用方不是该团队或该子代理的父级/leader，操作被拒绝。
    #[error("agent {agent_id} does not belong to this caller")]
    NotOwner {
        /// 调用方试图操作、但归属他人的代理标识。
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

    /// 会话不存在；`session_id` 是请求的会话标识。
    ///
    /// 拆分备注（2026-12-16）：与 `SubagentError` 的同名变体共享语义（成员/子代理会话都是普通
    /// 会话），两侧各持一份、码与文案一致。
    #[error("session {session_id} was not found")]
    SessionNotFound {
        /// 请求的会话标识。
        session_id: String,
    },

    /// 代理实例不存在；`agent_id` 是请求的代理标识。
    ///
    /// 拆分备注（2026-12-16）：与 `SubagentError` 的同名变体共享语义，两侧各持一份。
    #[error("agent {agent_id} was not found")]
    AgentNotFound {
        /// 请求的代理标识。
        agent_id: String,
    },

    /// 本宿主无法提供后台执行（任务运行时不可用，或继承型所需的会话分叉不可用）。
    ///
    /// 拆分备注（2026-12-16）：与 `SubagentError` 的同名变体共享语义，两侧各持一份。
    #[error("background execution is unavailable in this host")]
    BackgroundUnavailable,

    /// 代理运行时的实例容量已满，新建实例被拒绝；已有实例继续运行。
    ///
    /// 与 `SubagentError::InstanceLimit` 共享语义：后者是子代理派发的容量拒绝，这里是
    /// 团队派生/唤醒的容量拒绝。工具按 `code()` 给模型一句可执行说明，而不是把它当成
    /// 可重试的运行失败。
    #[error("the agent runtime instance limit was reached")]
    InstanceLimit,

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

    /// 请求的运行位置不被本宿主支持（例如本机没有 tmux、或 iTerm2 只在 macOS 可用）。
    #[error("runtime location {location} is not supported")]
    UnsupportedRuntime {
        /// 请求的运行位置名。
        location: String,
        /// 可操作的补救说明：缺什么、要在哪里启动、或这一版为什么不支持。
        ///
        /// 只用于展示（工具错误载荷与界面），**不进入 `Display`**：稳定文案不随本机事实变化，
        /// 错误码恒为 `unsupported_runtime`。字段可缺省，旧调用方按 `None` 处理。
        hint: Option<String>,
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

    /// 审批服务缺席，无法回填审批身份或回复询问。
    #[error("the approval service is unavailable")]
    ApprovalUnavailable,

    /// 操作被取消，通常是代次退出或调用方主动中止。
    #[error("the operation was cancelled")]
    Cancelled,

    /// 团队层内部状态不一致，兜底用；`detail` 说明哪里不符预期。
    #[error("the agent team layer failed: {detail}")]
    Internal {
        /// 内部失败的具体说明。
        ///
        /// 原文原样保留，可能含本机路径：只用于进程内诊断，不得进入工具载荷、SSE 正文或日志属性。
        detail: String,
    },
}

impl AgentTeamError {
    /// 返回这个错误的稳定 `snake_case` 错误码。
    ///
    /// 错误码供工具错误载荷（`ToolBodyOutput::Denied { code }`）和上层判断使用，因此
    /// 与 `Display` 文案解耦：文案可以改，码不行。`#[non_exhaustive]` 保证新增变体
    /// 时这里会先编译失败，提醒补码。
    pub fn code(&self) -> &'static str {
        match self {
            Self::MissingField { .. } => "missing_field",
            Self::NotOwner { .. } => "not_owner",
            Self::TeamNotFound { .. } => "team_not_found",
            Self::TeamExists { .. } => "team_exists",
            Self::MembersStillActive { .. } => "members_still_active",
            Self::MemberNotFound { .. } => "member_not_found",
            Self::MemberExists { .. } => "member_exists",
            Self::SessionNotFound { .. } => "session_not_found",
            Self::AgentNotFound { .. } => "agent_not_found",
            Self::BackgroundUnavailable => "background_unavailable",
            Self::InstanceLimit => "instance_limit",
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
            Self::ApprovalUnavailable => "approval_unavailable",
            Self::Cancelled => "cancelled",
            Self::Internal { .. } => "internal",
        }
    }
}
