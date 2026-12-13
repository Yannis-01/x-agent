//! `GET /api/v2/session/status`：返回全部已发布实例所属会话的忙闲状态。

use super::{
    ApiResult, Generation, agent_error, error_response, runtime_unavailable, unauthenticated,
};
use agent_runtime_contracts::execution_and_scheduling::{AgentSnapshot, VisibilityStatus};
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
use std::sync::Arc;

/// 把一份实例快照投影成契约里的状态值。
///
/// 直接取 `snapshot.agent_state.status`（Runtime 由实例事实与 Run/Loop 算出的
/// idle / busy / requires_action），本层不做任何判定；`requires_action` 对应
/// `ask` 已发出、`reply` 尚未到达的会话。
fn status_value(snapshot: &AgentSnapshot) -> SessionStatusMapValueValue {
    match snapshot.agent_state.status {
        VisibilityStatus::Idle => idle(),
        VisibilityStatus::Busy => busy(),
        VisibilityStatus::RequiresAction => requires_action(),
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

/// 读取 Runtime 的实例目录，把每份快照的 `status` 投影成「会话标识 → 状态」映射。
fn session_statuses(generation: &Generation) -> ApiResult<SessionStatusMap> {
    let snapshots = generation.runtime.api.list().map_err(agent_error)?;
    Ok(snapshots
        .into_iter()
        .map(|snapshot| {
            (
                snapshot.identity.session_id.to_string(),
                status_value(&snapshot),
            )
        })
        .collect())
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
    match session_statuses(&generation) {
        Ok(statuses) => {
            // Keep the legacy status document identical. Opted-in clients bind
            // cancellation to the run they observed, even on a reused endpoint.
            let target = headers
                .get("x-codeagent-run-session")
                .and_then(|value| value.to_str().ok())
                .filter(|id| statuses.contains_key(*id))
                .and_then(|id| {
                    generation
                        .runtime
                        .api
                        .active_run(&core_contracts::SessionId::from(id.to_owned()))
                        .ok()
                        .flatten()
                });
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
