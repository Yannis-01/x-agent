//! `POST /api/v2/session/{session_id}/abort`：中止会话当前活动的 Run。

use super::{
    ApiResult, Generation, agent_error, error_response, problem, runtime_unavailable,
    unauthenticated, valid_session_id,
};
use agent_runtime_contracts::execution_and_scheduling::{AbortDisposition, AgentError, RunId};
use axum::{
    Json,
    extract::{Extension, Path},
    http::StatusCode,
    response::{IntoResponse, Response},
};
use core_contracts::SessionId;
use core_runtime_services::http_server::RequestPrincipal;
use std::sync::Arc;

/// 按会话停止当前活动 Run；排队输入不动，返回是否受理了中止请求。
async fn abort_active_run(
    generation: &Generation,
    session_id: &str,
    expected: Option<RunId>,
) -> ApiResult<bool> {
    if !valid_session_id(session_id) {
        return Err(Box::new(problem("validation", "invalid session id", false)));
    }
    let id = SessionId::from(session_id.to_owned());
    let api = &generation.runtime.api;
    let targeted = expected.is_some();
    let result = match expected {
        Some(run) => api.abort_run(&id, run).await,
        None => api.abort(&id).await,
    };
    let stale = || {
        Box::new(problem(
            "conflict",
            "active run changed; refresh before cancelling",
            false,
        ))
    };
    let accepted = match result {
        Ok(receipt)
            if targeted
                && matches!(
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
        ) if targeted => return Err(stale()),
        Ok(receipt) => matches!(
            receipt.disposition,
            AbortDisposition::Accepted | AbortDisposition::AlreadyInterrupting
        ),
        // 会话没有活动实例时没有可中止的 Run，按未受理返回而不是报错。
        Err(AgentError::NotFound | AgentError::Disposed | AgentError::Closing) => false,
        Err(error) => return Err(agent_error(error)),
    };
    Ok(accepted)
}

/// abort 的 HTTP 边界：只做提取，协议映射交给 `abort_active_run`。
///
/// `generation` 是注册路由时绑定的本次代次依赖；代次已退役时由调用方传入 `None`。
pub async fn abort(
    generation: Option<Arc<Generation>>,
    principal: Option<Extension<RequestPrincipal>>,
    Path(session_id): Path<String>,
    headers: axum::http::HeaderMap,
) -> Response {
    // 调用者身份只由宿主在凭据检查通过后写入；没有身份说明请求未经宿主鉴别。
    if principal.is_none() {
        return error_response(Box::new(unauthenticated()));
    }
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
    match abort_active_run(&generation, &session_id, expected).await {
        Ok(accepted) => (StatusCode::OK, Json(accepted)).into_response(),
        Err(error) => error_response(error),
    }
}
