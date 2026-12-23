//! subagent 插件对外统一的结构化错误。
//!
//! 派发链路的每一层（定义、门控、执行、结果、恢复）都返回同一个 [`SubagentError`]，
//! 聚合层不必为每层定义薄错误再做映射。变体按“哪件事失败了”划分，`Display` 只写人能
//! 读的说明，不包含文件内容或提示词。
//!
//! `detail` 字段是唯一的例外：它保留上游原文，**可能含本机绝对路径**。它只留在
//! 进程内（错误对象本身），既不进工具载荷，也不进 SSE 正文与日志属性——需要跨出
//! 进程的地方一律用 [`SubagentError::code`] 给出的稳定错误码，以及
//! [`SubagentError::cause`] 给出的稳定失败原因。
//!
//! [`SubagentError::code`] 给出 `snake_case` 的稳定错误码，供工具错误载荷
//! 使用。错误码是契约的一部分：实现调整时不得改动已有变体的码。
//!
//! # 两层原因
//!
//! `code` 只说明“哪一类失败”（`runtime`、`task`、`agent_type_not_found`……）；同一个
//! `runtime` 背后可能是建会话失败、Loop 建不出来，也可能是模型请求失败——只给类别时，
//! 调用方与模型看到的都是同一句“运行失败”，无法判断该重试、换参数还是看日志。
//! 因此 `Runtime` 与 `Task` 另带 `cause`：**可外传的稳定原因码**，例如
//! `agent.runtime.session_create_failed`、`loop.ModelRequest/HandlerFailed`、
//! `session.transcript_failed`。它只由标识组成，不含上游自由文本、提示词与本机路径，
//! 因此可以进入工具拒绝文案与任务摘要；`detail` 仍然只留在进程内。

/// 派发链路所有可能失败的原因。
///
/// 枚举标记为 `#[non_exhaustive]`：后续补齐上游降级路径时可能新增变体，消费方必须
/// 写通配分支。
#[derive(Clone, Debug, Eq, PartialEq, thiserror::Error)]
#[non_exhaustive]
pub enum SubagentError {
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

    /// 代理运行时的实例容量已满，新建实例被拒绝；已有实例继续运行。
    ///
    /// 与 [`Self::ConcurrencyExceeded`] 的区别：后者是同一父会话的并发子代理上限，这里是
    /// 运行时的全局实例容量。容量拒绝不是"这次派发本身失败"，而是"现在无法新建实例"，
    /// 派发工具据此对模型说清该做什么，而不是把它当成可重试的运行失败。
    #[error("the agent runtime instance limit was reached")]
    InstanceLimit,

    /// 嵌套调用只能同步派发，不得请求后台或继承型。
    #[error("nested agents may only dispatch synchronously")]
    NestedAsyncSubagentNotAllowed,

    /// 静默只服务异步形态（后台与继承型 fork）；同步派发请求静默被拒绝。
    ///
    /// 静默的语义（不落盘、不登记任务、只留内存记录、按标识等待）依赖异步受理；同步形态在
    /// 父回合内阻塞并把结果直接交回调用方，没有可静默的东西。
    #[error("silent dispatch requires an asynchronous run mode")]
    SilentRequiresAsync,

    /// 本宿主无法提供后台执行（任务运行时不可用，或继承型所需的会话分叉不可用）。
    #[error("background execution is unavailable in this host")]
    BackgroundUnavailable,

    /// 继承型子代理要求交互式会话，当前会话不满足。
    #[error("inherited subagents require an interactive session")]
    InheritForkNotInteractive,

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

    /// 请求的模式不被接受；`mode` 是请求的模式名。
    ///
    /// 派发层校验定义与请求里的权限模式名（六个 camelCase 取值之一）；团队侧的成员模式
    /// 校验同名同码，两侧各持一份。
    #[error("the mode {mode} is not supported")]
    InvalidMode {
        /// 请求的模式名。
        mode: String,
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
        /// 可外传的稳定失败原因码，见 [`SubagentError::cause`]。
        ///
        /// 只允许标识（上游 `AgentError::code` 一类的稳定码，或本层定义的分类码）；映射点
        /// 拿不到可外传的原因时为 `None`，调用方退回按 [`SubagentError::code`] 的固定文案。
        cause: Option<String>,
    },

    /// 任务运行时调用失败；`detail` 是上游给出的原因。
    #[error("the task operation failed: {detail}")]
    Task {
        /// 任务操作失败的原因。
        ///
        /// 上游原文原样保留，可能含本机路径：只用于进程内诊断，不得进入工具载荷、SSE 正文或日志属性。
        detail: String,
        /// 可外传的稳定失败原因码，见 [`SubagentError::cause`]。
        ///
        /// 只允许标识；拿不到可外传的原因时为 `None`。
        cause: Option<String>,
    },

    /// 操作被取消，通常是代次退出或调用方主动中止。
    #[error("the operation was cancelled")]
    Cancelled,

    /// 派发层内部状态不一致，兜底用；`detail` 说明哪里不符预期。
    #[error("the subagent dispatch layer failed: {detail}")]
    Internal {
        /// 内部失败的具体说明。
        ///
        /// 原文原样保留，可能含本机路径：只用于进程内诊断，不得进入工具载荷、SSE 正文或日志属性。
        detail: String,
    },
}

impl SubagentError {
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
            Self::InstanceLimit => "instance_limit",
            Self::NestedAsyncSubagentNotAllowed => "nested_async_subagent_not_allowed",
            Self::SilentRequiresAsync => "silent_requires_async",
            Self::BackgroundUnavailable => "background_unavailable",
            Self::InheritForkNotInteractive => "inherit_fork_not_interactive",
            Self::SessionNotFound { .. } => "session_not_found",
            Self::AgentNotFound { .. } => "agent_not_found",
            Self::SessionRecordMissing { .. } => "session_record_missing",
            Self::NotOwner { .. } => "not_owner",
            Self::InvalidMode { .. } => "invalid_mode",
            Self::ModelAliasUnresolved { .. } => "model_alias_unresolved",
            Self::Meta { .. } => "meta",
            Self::Runtime { .. } => "runtime",
            Self::Task { .. } => "task",
            Self::Cancelled => "cancelled",
            Self::Internal { .. } => "internal",
        }
    }

    /// 返回可外传的稳定失败原因码。
    ///
    /// 与 [`SubagentError::code`] 的分工：`code` 是失败类别，`cause` 是这一类失败里
    /// **具体为什么**（建会话失败、Loop 建不出来、模型请求失败……）。原因码只由稳定标识
    /// 组成——上游 `AgentError::code`、本层定义的事件/枚举名——因此可以进入工具拒绝文案
    /// 与任务摘要；上游自由文本仍只在 `detail` 里，不跨出进程。
    ///
    /// 只有 `Runtime` 与 `Task` 带原因：其余变体本身就是精确结论（代理类型不存在、
    /// 并发超限、取消……），不需要再细分。没有可外传原因时为 `None`。
    pub fn cause(&self) -> Option<&str> {
        match self {
            Self::Runtime { cause, .. } | Self::Task { cause, .. } => cause.as_deref(),
            _ => None,
        }
    }
}
