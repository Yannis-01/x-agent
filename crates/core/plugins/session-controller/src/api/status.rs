//! `GET /api/v1|v2/session/status`：返回全部已发布实例所属会话的忙闲状态。

use super::{
    ApiResult, Generation, agent_error, error_response, runtime_unavailable, unauthenticated,
};
use agent_runtime_contracts::execution_and_scheduling::RunId;
use axum::{
    Json,
    extract::Extension,
    http::StatusCode,
    response::{IntoResponse, Response},
};
use core_runtime_services::http_server::RequestPrincipal;
use core_wire::responses::session::{
    SessionStatusMap, SessionStatusMapValueValue, SessionStatusMapValueValueBusy,
    SessionStatusMapValueValueBusyType, SessionStatusMapValueValueIdle,
    SessionStatusMapValueValueIdleType, SessionStatusMapValueValueRequiresAction,
    SessionStatusMapValueValueRequiresActionType,
};
use session_state_contracts::SessionStatus;
use std::sync::Arc;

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

/// 由原目录确定查询范围，同一会话的状态和响应头来自同一次串行读取。
fn session_statuses(
    generation: &Generation,
    target: Option<&str>,
) -> ApiResult<(SessionStatusMap, Option<RunId>)> {
    let snapshots = generation.runtime.api.list().map_err(agent_error)?;
    let mut statuses = SessionStatusMap::default();
    let mut active_run = None;
    for snapshot in snapshots {
        let sid = snapshot.identity.session_id;
        let Some(controls) = &generation.controls else {
            // 旧内核的实例快照没有 V2 控制服务，保持其原协议。
            let status = crate::event::kernel_status(snapshot.agent_state.status);
            if target == Some(sid.as_str()) {
                active_run = generation.runtime.api.active_run(&sid).ok().flatten();
            }
            statuses.insert(sid.to_string(), status_value(status));
            continue;
        };
        let status = generation
            .state
            .call(|state, _| state.api.get_status(&sid))
            .map_err(|_| Box::new(runtime_unavailable()))?
            .map_err(|_| Box::new(runtime_unavailable()))?
            .status;
        if target == Some(sid.as_str()) {
            active_run = controls
                .call(|runtime, _| runtime.api.active_run(&sid))
                .map_err(|_| Box::new(runtime_unavailable()))?
                .map_err(agent_error)?
                .active_run;
        }
        statuses.insert(sid.to_string(), status_value(status));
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
