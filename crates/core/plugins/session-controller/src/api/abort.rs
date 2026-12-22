//! 按会话中断当前 Run 或命令；指定 Run 时不允许回退。

use super::{
    ApiResult, Generation, agent_error, error_response, problem, runtime_unavailable,
    unauthenticated, valid_session_id,
};
use agent_plugin_http::{Json, Path};
use agent_runtime_contracts::execution_and_scheduling::{AbortDisposition, AgentError, RunId};
use axum::{
    extract::Extension,
    http::StatusCode,
    response::{IntoResponse, Response},
};
use core_contracts::SessionId;
use core_runtime_services::http_server::RequestPrincipal;
use core_wire::requests::prompt::SessionAbortPath;
use core_wire::responses::{
    prompt::SessionAbortResponse200, session::SessionStatus as PublicSessionStatus,
};
use session_state_contracts::{
    SessionStateService, SessionStatus as StateSessionStatus, with_session_abort,
};
use std::sync::Arc;

/// 只分派一次中断；排队输入不动，返回是否命中执行。
async fn abort_active_run(
    generation: &Generation,
    session_id: &str,
    expected: Option<RunId>,
    principal: &RequestPrincipal,
) -> ApiResult<bool> {
    if !valid_session_id(session_id) {
        return Err(Box::new(problem("validation", "invalid session id", false)));
    }
    let id = SessionId::from(session_id.to_owned());
    let Some(run) = expected else {
        let key = super::queue::principal_key(principal);
        let (result, matched) = generation
            .root
            .get::<SessionStateService>()
            .map_err(|_| Box::new(runtime_unavailable()))?
            .call(|state, _| with_session_abort(&key, || state.api.abort(&id)))
            .map_err(|_| Box::new(runtime_unavailable()))?;
        result.map_err(super::queue::state_error)?;
        return Ok(matched);
    };
    let result = generation.runtime.api.abort_run(&id, run).await;
    let stale = || {
        Box::new(problem(
            "conflict",
            "active run changed; refresh before cancelling",
            false,
        ))
    };
    let accepted = match result {
        Ok(receipt)
            if matches!(
                receipt.disposition,
                AbortDisposition::StaleRun | AbortDisposition::NotRunning
            ) =>
        {
            return Err(stale());
        }
        Err(
            AgentError::NotFound
            | AgentError::Disposed
            | AgentError::Closing
            | AgentError::StaleInstance,
        ) => return Err(stale()),
        Ok(receipt) => matches!(
            receipt.disposition,
            AbortDisposition::Accepted | AbortDisposition::AlreadyInterrupting
        ),
        Err(error) => return Err(agent_error(error)),
    };
    Ok(accepted)
}

/// 读取会话状态并投影为公开响应中的状态枚举。
fn session_status(
    generation: &Generation,
    session_id: &SessionId,
) -> ApiResult<PublicSessionStatus> {
    let status = generation
        .root
        .get::<SessionStateService>()
        .map_err(|_| Box::new(runtime_unavailable()))?
        .call(|state, _| state.api.get_status(session_id))
        .map_err(|_| Box::new(runtime_unavailable()))?
        .map_err(|_| Box::new(runtime_unavailable()))?
        .status;
    Ok(match status {
        StateSessionStatus::Idle => PublicSessionStatus::Idle,
        StateSessionStatus::Busy => PublicSessionStatus::Busy,
        StateSessionStatus::RequiresAction => PublicSessionStatus::RequiresAction,
    })
}

/// abort 的 HTTP 边界：只做提取，协议映射交给 `abort_active_run`。
///
/// `generation` 是注册路由时绑定的本次代次依赖；代次已退役时由调用方传入 `None`。
pub async fn abort(
    generation: Option<Arc<Generation>>,
    principal: Option<Extension<RequestPrincipal>>,
    Path(SessionAbortPath { session_id }): Path<SessionAbortPath>,
    headers: axum::http::HeaderMap,
) -> Response {
    // 调用者身份只由宿主在凭据检查通过后写入；没有身份说明请求未经宿主鉴别。
    let Some(Extension(principal)) = principal else {
        return error_response(Box::new(unauthenticated()));
    };
    let Some(generation) = generation else {
        return error_response(Box::new(runtime_unavailable()));
    };
    let mut values = headers.get_all("x-codeagent-expected-run").iter();
    let expected = match (values.next(), values.next()) {
        (None, None) => None,
        (Some(raw), None)
            if raw.len() <= 256
                && !raw.is_empty()
                && raw.as_bytes().iter().all(u8::is_ascii_graphic) =>
        {
            Some(RunId::new(raw.to_str().expect("ASCII run id").to_owned()))
        }
        _ => {
            return error_response(Box::new(problem(
                "validation",
                "invalid expected run",
                false,
            )));
        }
    };
    match abort_active_run(&generation, &session_id, expected, &principal).await {
        Ok(accepted) => {
            let id = SessionId::from(session_id.clone());
            match session_status(&generation, &id) {
                Ok(status) => (
                    StatusCode::OK,
                    Json::<SessionAbortResponse200>(SessionAbortResponse200 {
                        id: session_id,
                        status,
                        aborted: accepted,
                    }),
                )
                    .into_response(),
                Err(error) => error_response(error),
            }
        }
        Err(error) => error_response(error),
    }
}
