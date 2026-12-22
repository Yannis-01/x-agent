//! `GET /api/v1|v2/session/status`：返回当前开放会话的忙闲状态。

use super::{
    ApiResult, Generation, agent_error, error_response, runtime_unavailable, unauthenticated,
};
use agent_runtime_contracts::execution_and_scheduling::{AgentError, RunId};
use axum::{
    Json,
    extract::Extension,
    http::StatusCode,
    response::{IntoResponse, Response},
};
use core_contracts::SessionId;
use core_runtime_services::http_server::RequestPrincipal;
use core_wire::responses::session::{
    SessionStatusMap, SessionStatusMapValueValue, SessionStatusMapValueValueBusy,
    SessionStatusMapValueValueBusyType, SessionStatusMapValueValueIdle,
    SessionStatusMapValueValueIdleType, SessionStatusMapValueValueRequiresAction,
    SessionStatusMapValueValueRequiresActionType,
};
use session_state_contracts::SessionStatus;
use std::{collections::BTreeSet, sync::Arc};

/// 将组合视图中的状态投影到原 HTTP 契约。
fn status_value(status: SessionStatus) -> SessionStatusMapValueValue {
    match status {
        SessionStatus::Idle => idle(),
        SessionStatus::Busy => busy(),
        SessionStatus::RequiresAction => requires_action(),
    }
}

fn requires_action() -> SessionStatusMapValueValue {
    SessionStatusMapValueValue::RequiresAction(SessionStatusMapValueValueRequiresAction {
        field_type: SessionStatusMapValueValueRequiresActionType::RequiresAction,
        // ask/reply 尚未接入，暂无工具与请求明细。
        details: None,
    })
}

fn idle() -> SessionStatusMapValueValue {
    SessionStatusMapValueValue::Idle(SessionStatusMapValueValueIdle {
        field_type: SessionStatusMapValueValueIdleType::Idle,
    })
}

fn busy() -> SessionStatusMapValueValue {
    SessionStatusMapValueValue::Busy(SessionStatusMapValueValueBusy {
        field_type: SessionStatusMapValueValueBusyType::Busy,
    })
}

/// 合并 Session State 与 Runtime 的会话目录：空闲新会话由 State 登记，活动 Run 仍单独查询 Runtime。
fn session_statuses(
    generation: &Generation,
    target: Option<&str>,
) -> ApiResult<(SessionStatusMap, Option<RunId>)> {
    let snapshots = generation.runtime.api.list().map_err(agent_error)?;
    let state_sessions = generation
        .state
        .call(|state, _| state.api.list_sessions())
        .map_err(|_| Box::new(runtime_unavailable()))?
        .map_err(|_| Box::new(runtime_unavailable()))?;
    let mut session_ids = BTreeSet::new();
    session_ids.extend(state_sessions.into_iter().map(|sid| sid.to_string()));
    session_ids.extend(
        snapshots
            .iter()
            .map(|snapshot| snapshot.identity.session_id.to_string()),
    );
    let mut statuses = SessionStatusMap::default();
    let mut active_run = None;
    for sid in session_ids {
        let session_id = SessionId::from(sid);
        let status = generation
            .state
            .call(|state, _| state.api.get_status(&session_id))
            .map_err(|_| Box::new(runtime_unavailable()))?
            .map_err(|_| Box::new(runtime_unavailable()))?
            .status;
        if target == Some(session_id.as_str()) {
            active_run = match generation.runtime.api.active_run(&session_id) {
                Ok(run) => run,
                Err(AgentError::NotFound) => None,
                Err(error) => return Err(agent_error(error)),
            };
        }
        statuses.insert(session_id.to_string(), status_value(status));
    }
    Ok((statuses, active_run))
}

/// status 的 HTTP 边界：只做提取，投影与错误映射交给 `session_statuses`。
///
/// `generation` 是注册路由时绑定的本次代次依赖；代次已退役时由调用方传入 `None`。
pub async fn status(
    generation: Option<Arc<Generation>>,
    principal: Option<Extension<RequestPrincipal>>,
    headers: axum::http::HeaderMap,
) -> Response {
    // 调用者身份只由宿主在凭据检查通过后写入；没有身份说明请求未经宿主鉴别。
    if principal.is_none() {
        return error_response(Box::new(unauthenticated()));
    }
    let Some(generation) = generation else {
        return error_response(Box::new(runtime_unavailable()));
    };
    let session = headers
        .get("x-codeagent-run-session")
        .and_then(|value| value.to_str().ok());
    match session_statuses(&generation, session) {
        Ok((statuses, target)) => {
            let mut response = (StatusCode::OK, Json(statuses)).into_response();
            if let Some(value) = target.and_then(|run| run.to_string().parse().ok()) {
                response
                    .headers_mut()
                    .insert("x-codeagent-active-run", value);
            }
            response.headers_mut().insert(
                "cache-control",
                axum::http::HeaderValue::from_static("no-store"),
            );
            response
        }
        Err(error) => error_response(error),
    }
}
