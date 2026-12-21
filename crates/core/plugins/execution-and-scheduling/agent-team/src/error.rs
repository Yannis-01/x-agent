//! 上游错误到 [`AgentTeamError`] 的映射。
//!
//! 协同层对外只抛一个结构化错误，聚合层不必为每个上游定义薄错误。这里的函数是**唯一**的
//! 翻译点：每个上游枚举按变体一一对应到最接近的 [`AgentTeamError`] 变体，不丢变体、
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
//! 日志属性。工具与 SSE 对外只给 [`AgentTeamError::code`] 加一句固定文案。

use agent_runtime_contracts::execution_and_scheduling::AgentError;
use agent_team_contracts::AgentTeamError;
use context_management_contracts::session::SessionError;
use core_contracts::SessionId;
use subagent_contracts::ports::TaskError;

/// 映射 `AgentRuntimeService` 的调用错误。
///
/// `CancelledBeforeStart` 是取消而不是失败，单独保留；`InstanceLimit` 是容量拒绝，
/// 单独保留给团队工具，让它能给模型一句可执行说明；其余变体一律归到
/// [`AgentTeamError::Runtime`]，并以 `AgentError::code`（上游承诺的稳定标识）作为
/// `detail`。
///
/// 末尾的通配分支是**有意的**：上游 `code()` 才是契约，上游新增变体时一律落到 `Runtime`，
/// 我们不需要逐变体跟进。`AgentError` 是无载荷枚举，`SessionNotFound` 也走这条路——它取不回
/// 会话标识，需要带标识的错误请用 [`session_error`]。
///
/// `detail` 是上游原文，按模块级规则不得进入工具载荷、SSE 正文或日志属性。
pub(crate) fn agent_error(error: AgentError) -> AgentTeamError {
    match error {
        AgentError::CancelledBeforeStart => AgentTeamError::Cancelled,
        AgentError::InstanceLimit => AgentTeamError::InstanceLimit,
        other => AgentTeamError::Runtime {
            detail: other.code().to_owned(),
        },
    }
}

/// 映射 `SessionService` 的调用错误。
///
/// `NotFound` 用调用点已知的标识补全；其余会话状态与持久化失败归到
/// [`AgentTeamError::Runtime`]。
///
/// 标识参数是 `impl Display` 而不是 [`SessionId`]：同步执行创建的子会话标识等于子代理标识，
/// 调用点手里只有 `AgentId`，两者都只能用于补全错误文案。换标识类型不改变映射语义。
///
/// `InvalidInput` 与 `Internal` 都归到 [`AgentTeamError::Internal`]：前者是**已知的
/// 契约缺口**——`AgentTeamError` 目前没有「调用方可修正的入参错误」变体，缺口有意留在
/// 本任务之外，关闭方式是给 `agent-team-contracts` 的 `AgentTeamError` 增加
/// 这样一个变体（该枚举标记 `#[non_exhaustive]`，新增变体对消费方兼容），再把这里的映射改过去。
///
/// `detail` 是上游原文，按模块级规则不得进入工具载荷、SSE 正文或日志属性。
pub(crate) fn session_error(
    session_id: &impl std::fmt::Display,
    error: SessionError,
) -> AgentTeamError {
    match error {
        SessionError::NotFound => AgentTeamError::SessionNotFound {
            session_id: session_id.to_string(),
        },
        SessionError::InvalidInput(detail) => AgentTeamError::Internal {
            detail: format!("invalid session request: {detail}"),
        },
        SessionError::Internal(detail) => AgentTeamError::Internal { detail },
        SessionError::AlreadyExists => AgentTeamError::Runtime {
            detail: "the session already exists".into(),
        },
        SessionError::StaleRevision { .. } => AgentTeamError::Runtime {
            detail: "the session messages changed concurrently".into(),
        },
        SessionError::PersistenceDisabled | SessionError::PersistenceFenced => {
            AgentTeamError::Runtime {
                detail: "the session cannot be persisted in this host".into(),
            }
        }
        SessionError::FileAlreadyExists(_) => AgentTeamError::Runtime {
            detail: "the session transcript file already exists".into(),
        },
        SessionError::Transcript(_) => AgentTeamError::Runtime {
            detail: "the session transcript operation failed".into(),
        },
        SessionError::CloseIncomplete(_) => AgentTeamError::Runtime {
            detail: "the session did not close completely".into(),
        },
    }
}

/// 映射任务运行时的调用错误。
///
/// 端口不可用是降级信号，直接对应 [`AgentTeamError::BackgroundUnavailable`]：后台派发
/// 按同步执行，团队不登记任务。其余任务侧失败归到 [`AgentTeamError::Task`]，`detail`
/// 保留任务编号与可读原因。尾部通配分支与 [`agent_error`] 同理：新增的上游变体先落 `Task`。
///
/// 端口没有 `Conflict` 变体：登记簿不暴露状态版本号，状态被并发改动不是可区分的失败，因此
/// 这里也没有对应的分支。
///
/// `detail` 是上游原文，按模块级规则不得进入工具载荷、SSE 正文或日志属性。
pub(crate) fn task_error(error: TaskError) -> AgentTeamError {
    match error {
        TaskError::Unavailable => AgentTeamError::BackgroundUnavailable,
        TaskError::NotFound { task_id } => AgentTeamError::Task {
            detail: format!("task {task_id} was not found"),
        },
        TaskError::QuotaExhausted => AgentTeamError::Task {
            detail: "the task quota is exhausted".into(),
        },
        TaskError::InvalidInput { detail } => AgentTeamError::Task {
            detail: format!("invalid task request: {detail}"),
        },
        other => AgentTeamError::Task {
            detail: other.to_string(),
        },
    }
}

#[cfg(test)]
#[path = "../tests/unit/error/tests.rs"]
mod tests;
