//! HTTP 与会话 WebSocket 共用运行时审批的验证、绑定及持久回执。

use super::{ApprovalError, accepted, durable, owner, parse_decision};
use crate::{ServerState, service::LocalAccess, validation_response};
use axum::{http::HeaderMap, response::Response};
use serde::Deserialize;

/// 运行时签发的审批由宿主保留原绑定，消费端提交决定、版本和幂等标识。
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct RuntimeDecision {
    pub(super) request_id: String,
    pub(super) idempotency_key: String,
    approval_id: String,
    pub(super) turn_state_version: i64,
    decision: String,
}

impl RuntimeDecision {
    pub(crate) fn request_id(&self) -> &str {
        &self.request_id
    }
}

pub(super) async fn http_response(
    state: ServerState,
    headers: HeaderMap,
    approval_id: String,
    input: RuntimeDecision,
    access: Option<LocalAccess>,
) -> Response {
    tokio::task::spawn_blocking(move || {
        // 请求中断时阻塞写入可能仍在执行，保留原服务的实例生命周期。
        execute(
            &state,
            &headers,
            &input,
            Some(&approval_id),
            None,
            access.is_some(),
        )
    })
    .await
    .unwrap_or_else(|_| accepted(Err(ApprovalError::OutcomeUnknown)))
}

pub(crate) fn execute(
    state: &ServerState,
    headers: &HeaderMap,
    input: &RuntimeDecision,
    expected_approval: Option<&str>,
    expected_session: Option<&str>,
    actual_listener: bool,
) -> Response {
    let Some((decision, _)) = parse_decision(&input.decision) else {
        return validation_response("decision must be approved, denied, or cancelled", None);
    };
    if expected_approval.is_some_and(|id| id != input.approval_id) {
        return validation_response("approval identifier must match the request path", None);
    }
    if input.request_id.trim().is_empty()
        || input.idempotency_key.trim().is_empty()
        || input.turn_state_version < 0
    {
        return validation_response(
            "approval response requires request, idempotency and version",
            None,
        );
    }
    let result = owner::decision_owner(state, headers, &input.approval_id, actual_listener)
        .and_then(|owner| {
            durable::respond_linked(
                state,
                &input.approval_id,
                input,
                decision,
                owner.as_ref(),
                expected_session,
            )
        });
    accepted(result.map(|()| input.approval_id.clone()))
}
