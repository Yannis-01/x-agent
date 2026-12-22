//! 建子会话：把派发计划翻译成 `CreateSessionParams`，并映射会话错误。
//!
//! 同步与后台共用这一步；继承型 fork 走 `fork_session`，不从零建会话。参数一一对应：
//! `session_id = agent_id`（子代理标识等于子会话标识）、`parent_session_id = plan.parent_session_id`、
//! `agent = definition_name`，权限模式按 [`permission_mode`] 映射，工作目录按 `cwd` 覆写
//! （`None` 表示跟随父会话当前的工作目录）。
//!
//! # 两级权限模式名
//!
//! 定义文件里写 camelCase（`acceptEdits` 等），会话参数要 snake_case（`accept_edits` 等），因此
//! [`session_permission_mode`] 与 [`permission_mode`] 分两步：前一步只翻写，后一步解析成
//! [`PermissionMode`] 并对不认识的名称记一次 WARN 后回退会话默认——猜一个模式等于悄悄放宽或收紧
//! 权限。

use context_management_contracts::context::PermissionMode;
use context_management_contracts::session::service::SessionService;
use context_management_contracts::session::{CreateSessionParams, SessionError};
use core_contracts::SessionId;
use std::path::PathBuf;
use subagent_contracts::SubagentError;

use crate::subagent::types::DispatchPlan;

/// 用计划里的标识建子会话，返回子会话标识供随后的 `run_agent` 使用。
///
/// `AlreadyExists` 归到 [`SubagentError::Internal`]（`detail` 为
/// `"session already exists"`）：子会话标识由派发层新铸，重复出现只可能是调用方重试了一次
/// 已经派发过的请求，那是调用方的 bug，不是“代理不存在”；后者会让调用方以为可以换个标识重试。
///
/// 其余错误按 `crate::error` 的唯一翻译点映射。
pub(crate) async fn create_child_session(
    session: &SessionService,
    plan: &DispatchPlan,
) -> Result<SessionId, SubagentError> {
    let session_id = SessionId::from(plan.agent_id.as_str());
    // 呈现快照里的权限模式保持定义侧 camelCase；会话参数要的是 snake_case。
    let session_mode = plan
        .presenter
        .permission_mode
        .as_deref()
        .map(session_permission_mode);
    let params = CreateSessionParams {
        session_id: Some(session_id.clone()),
        parent_session_id: Some(plan.parent_session_id.clone()),
        agent: Some(plan.definition_name.clone()),
        permission_mode: permission_mode(session_mode.as_deref()),
        cwd: working_directory(session, plan),
        ..CreateSessionParams::default()
    };
    session
        .api
        .create_session(params)
        .await
        .map_err(|error| match error {
            SessionError::AlreadyExists => SubagentError::Internal {
                detail: "session already exists".to_owned(),
            },
            other => crate::error::session_error(&plan.agent_id, other),
        })?;
    Ok(session_id)
}

/// 子会话的工作目录：调用方显式覆写优先，否则取父会话**当前**的工作目录。
///
/// `None` 原样交给会话服务会退到服务进程的工作目录：TUI 共用的服务进程在它自己的数据目录里
/// 运行，子代理因此会在另一个代码仓里工作（问题 #92），父会话的目录断言也对不上子会话。
///
/// 请求隔离的派发在子会话建好之后由 [`super::isolation::provision`] 把工作目录切进工作副本，
/// 因此这里先继承父会话目录不影响隔离；父会话目录取不到时保持 `None`，由会话服务按宿主默认
/// 处理，并记一条 WARN——子代理会因此落到别的目录里。
fn working_directory(session: &SessionService, plan: &DispatchPlan) -> Option<PathBuf> {
    if let Some(cwd) = plan.cwd.clone() {
        return Some(cwd);
    }
    match session.api.get_cwd(&plan.parent_session_id) {
        Ok(cwd) => Some(cwd),
        Err(_) => {
            // 错误正文可能带本机路径，只记“取不到”这个事实。
            agent_telemetry::event!(
                Warn,
                "the parent session working directory is unavailable; the child session keeps the host default",
            );
            tracing::warn!(
                target: crate::LOG_TARGET,
                parent_session_id = plan.parent_session_id.as_str(),
                "the parent session working directory is unavailable; the child session keeps the host default"
            );
            None
        }
    }
}

/// 定义侧权限模式名（camelCase）→ 会话参数名（snake_case）。
///
/// 不认识的名称原样返回，由 [`permission_mode`] 统一告警并回退会话默认值。
fn session_permission_mode(name: &str) -> String {
    match name {
        "acceptEdits" => "accept_edits".to_owned(),
        "dontAsk" => "dont_ask".to_owned(),
        "bypassPermissions" => "bypass_permissions".to_owned(),
        other => other.to_owned(),
    }
}

/// 把定义层给出的 `snake_case` 权限模式名映射成会话契约的 [`PermissionMode`]。
///
/// 不认识的名称不猜：返回 `None` 并记一次 WARN，回退会话默认模式，具体取哪个由会话/宿主决定。
pub(crate) fn permission_mode(name: Option<&str>) -> Option<PermissionMode> {
    let name = name?;
    let mode = match name {
        "default" => PermissionMode::Default,
        "plan" => PermissionMode::Plan,
        "accept_edits" => PermissionMode::AcceptEdits,
        "dont_ask" => PermissionMode::DontAsk,
        "bypass_permissions" => PermissionMode::BypassPermissions,
        "auto" => PermissionMode::Auto,
        _ => {
            agent_telemetry::event!(
                Warn,
                "the session permission mode is unknown; falling back to the session default mode",
            );
            tracing::warn!(
                target: crate::LOG_TARGET,
                { "error.type" = "unknown_permission_mode" },
                "the session permission mode is unknown; falling back to the session default mode"
            );
            return None;
        }
    };
    Some(mode)
}
