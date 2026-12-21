//! 上游错误到 [`SubagentError`] 的映射。
//!
//! 协同层对外只抛一个结构化错误，聚合层不必为每个上游定义薄错误。这里的函数是**唯一**的
//! 翻译点：每个上游枚举按变体一一对应到最接近的 [`SubagentError`] 变体，不丢变体、
//! 不 `todo!()`。
//!
//! `SessionMetaService` 的失败**不在这里**：裁决 55 要求面向用户的 `detail` 一律是固定文案，而
//! 元数据失败又只会出现在团队层（邮箱游标、归属指针），因此那些映射就落在邮箱层与身份层各自
//! 的实现里，直接给固定句子。
//!
//! # 文案脱敏规则
//!
//! 我们**不**改写上游原因字符串：`detail` 原样保留，运维才诊断得动。代价是它可能带上本机
//! 路径，因此这些字符串**只**允许留在进程内错误对象里——不得进入工具载荷、SSE 事件正文或
//! 日志属性。工具与 SSE 对外只给 [`SubagentError::code`] 加一句固定文案，需要细分时再用
//! `cause`（见下节）。
//!
//! # 可外传的原因码
//!
//! `detail` 里常见的上游码（`agent.runtime.loop_create_failed` 等）本身是稳定标识，丢掉它
//! 只会让调用方看到“运行失败”却无从判断下一步。因此每个映射点同时写 `cause`：上游
//! `AgentError::code` 原样使用；会话与任务侧用本模块定义的 `session.*` / `task.*` 分类码。
//! `cause` 只由标识组成，可以进入工具拒绝文案；`detail` 仍然只留在进程内。

use agent_runtime_contracts::execution_and_scheduling::AgentError;
use context_management_contracts::session::{ForkError, SessionError};
use core_contracts::SessionId;
use subagent_contracts::{SubagentError, TaskError};

/// 映射 `AgentRuntimeService` 的调用错误。
///
/// `CancelledBeforeStart` 是取消而不是失败，单独保留；`InstanceLimit` 是容量拒绝，
/// 单独保留给派发工具，让它能给模型一句可执行说明；其余变体一律归到
/// [`SubagentError::Runtime`]，并以 `AgentError::code`（上游承诺的稳定标识）作为
/// `detail` 与 `cause`：同一个码在两处取值相同，区别只在去向——`detail` 留在进程内，
/// `cause` 可以随工具拒绝文案出门。
///
/// 末尾的通配分支是**有意的**：上游 `code()` 才是契约，上游新增变体时一律落到 `Runtime`，
/// 我们不需要逐变体跟进。`AgentError` 是无载荷枚举，`SessionNotFound` 也走这条路——它取不回
/// 会话标识，需要带标识的错误请用 [`session_error`]。
///
/// `detail` 是上游原文，按模块级规则不得进入工具载荷、SSE 正文或日志属性。
pub(crate) fn agent_error(error: AgentError) -> SubagentError {
    match error {
        AgentError::CancelledBeforeStart => SubagentError::Cancelled,
        // 容量拒绝不是一次失败的任务，而是“现在建不出实例”：调用方据此停止重试，
        // 而不是把上游自由文本当成唯一线索。
        AgentError::InstanceLimit => SubagentError::InstanceLimit,
        other => SubagentError::Runtime {
            detail: other.code().to_owned(),
            cause: Some(other.code().to_owned()),
        },
    }
}

/// 映射 `SessionService` 的调用错误。
///
/// `NotFound` 用调用点已知的标识补全；其余会话状态与持久化失败归到
/// [`SubagentError::Runtime`]。
///
/// 标识参数是 `impl Display` 而不是 [`SessionId`]：同步执行创建的子会话标识等于子代理标识，
/// 调用点手里只有 `AgentId`，两者都只能用于补全错误文案。换标识类型不改变映射语义。
///
/// `InvalidInput` 与 `Internal` 都归到 [`SubagentError::Internal`]：前者是**已知的
/// 契约缺口**——`SubagentError` 目前没有「调用方可修正的入参错误」变体，缺口有意留在
/// 本任务之外，关闭方式是给 `subagent-contracts` 的 `SubagentError` 增加
/// 这样一个变体（该枚举标记 `#[non_exhaustive]`，新增变体对消费方兼容），再把这里的映射改过去。
///
/// `detail` 是上游原文，按模块级规则不得进入工具载荷、SSE 正文或日志属性。会话侧没有上游
/// 稳定码，因此 `cause` 用本层定义的 `session.*` 分类名（`session.transcript_failed` 等）：
/// 它描述的是“会话的哪一步失败”，比外层 `runtime` 细、比原文安全。
pub(crate) fn session_error(
    session_id: &impl std::fmt::Display,
    error: SessionError,
) -> SubagentError {
    match error {
        SessionError::NotFound => SubagentError::SessionNotFound {
            session_id: session_id.to_string(),
        },
        SessionError::InvalidInput(detail) => SubagentError::Internal {
            detail: format!("invalid session request: {detail}"),
        },
        SessionError::Internal(detail) => SubagentError::Internal { detail },
        SessionError::AlreadyExists => SubagentError::Runtime {
            detail: "the session already exists".into(),
            cause: Some("session.already_exists".into()),
        },
        SessionError::StaleRevision { .. } => SubagentError::Runtime {
            detail: "the session messages changed concurrently".into(),
            cause: Some("session.changed_concurrently".into()),
        },
        SessionError::PersistenceDisabled | SessionError::PersistenceFenced => {
            SubagentError::Runtime {
                detail: "the session cannot be persisted in this host".into(),
                cause: Some("session.persistence_unavailable".into()),
            }
        }
        SessionError::FileAlreadyExists(_) => SubagentError::Runtime {
            detail: "the session transcript file already exists".into(),
            cause: Some("session.transcript_exists".into()),
        },
        SessionError::Transcript(_) => SubagentError::Runtime {
            detail: "the session transcript operation failed".into(),
            cause: Some("session.transcript_failed".into()),
        },
        SessionError::CloseIncomplete(_) => SubagentError::Runtime {
            detail: "the session did not close completely".into(),
            cause: Some("session.close_incomplete".into()),
        },
    }
}

/// 映射 `SessionApi::fork_session` 的调用错误。
///
/// `Unsupported` 是**能力缺口**（宿主实现的 `SessionApi` 走了 trait 缺省实现），归到
/// [`SubagentError::BackgroundUnavailable`]：调用方据此知道换宿主或换形态才有意义。
///
/// `SessionNotFound` 用调用点已知的源会话标识补全。
///
/// `Persistence` 归到 [`SubagentError::Internal`]：分叉能力在场却分叉失败是**真实失败**，
/// 不是“本宿主无法提供后台执行”的降级信号。把持久化故障说成能力缺席会让调用方误以为绕开就行，
/// 也让运维看不到故障。`detail` 保留上游原因，桩实现（“会话分叉尚未实现”）与真实持久化故障
/// 因此可以区分。
///
/// `AnchorNotFound` 与 `InvalidInput` 归到 [`SubagentError::Internal`]，理由与
/// [`session_error`] 相同：契约层还没有「调用方可修正的入参错误」变体，缺口有意留着，等
/// `subagent-contracts` 补上该变体后再改这两处映射。
///
/// `detail` 是上游原文，按模块级规则不得进入工具载荷、SSE 正文或日志属性。
pub(crate) fn fork_error(session_id: &SessionId, error: ForkError) -> SubagentError {
    match error {
        ForkError::Unsupported => SubagentError::BackgroundUnavailable,
        ForkError::SessionNotFound => SubagentError::SessionNotFound {
            session_id: session_id.to_string(),
        },
        ForkError::AnchorNotFound => SubagentError::Internal {
            detail: "the fork anchor was not found".into(),
        },
        ForkError::InvalidInput(detail) => SubagentError::Internal {
            detail: format!("invalid fork request: {detail}"),
        },
        ForkError::Persistence(detail) => SubagentError::Internal {
            detail: format!("session forking is unavailable: {detail}"),
        },
    }
}

/// 映射任务运行时的调用错误。
///
/// 端口不可用是降级信号，直接对应 [`SubagentError::BackgroundUnavailable`]：后台派发
/// 按同步执行，团队不登记任务。其余任务侧失败归到 [`SubagentError::Task`]，`detail`
/// 保留任务编号与可读原因。尾部通配分支与 [`agent_error`] 同理：新增的上游变体先落 `Task`。
///
/// 端口没有 `Conflict` 变体：登记簿不暴露状态版本号，状态被并发改动不是可区分的失败，因此
/// 这里也没有对应的分支。
///
/// `detail` 是上游原文，按模块级规则不得进入工具载荷、SSE 正文或日志属性；`cause` 是本层
/// 定义的 `task.*` 分类码（`task.registration_refused` 一类由调用点给），可以外传。
pub(crate) fn task_error(error: TaskError) -> SubagentError {
    match error {
        TaskError::Unavailable => SubagentError::BackgroundUnavailable,
        TaskError::NotFound { task_id } => SubagentError::Task {
            detail: format!("task {task_id} was not found"),
            cause: Some("task.not_found".into()),
        },
        TaskError::QuotaExhausted => SubagentError::Task {
            detail: "the task quota is exhausted".into(),
            cause: Some("task.quota_exhausted".into()),
        },
        TaskError::InvalidInput { detail } => SubagentError::Task {
            detail: format!("invalid task request: {detail}"),
            cause: Some("task.invalid_input".into()),
        },
        // 上游新增变体先落到 `task.failed`：原因码是稳定分类，不转发上游自由文本。
        other => SubagentError::Task {
            detail: other.to_string(),
            cause: Some("task.failed".into()),
        },
    }
}

#[cfg(test)]
#[path = "../tests/unit/error/tests.rs"]
mod tests;
