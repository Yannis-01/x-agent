//! HTTP 与会话 WebSocket 共用运行时审批的验证、绑定及持久回执。
//!
//! 决定解析、字段校验、幂等回执与所有者/会话归属核对由审批插件持有；组合根只把
//! 本机身份解析为决定所有者，并提供宿主策略锁后端。

use super::{StandaloneApprovalBackend, owner};
use crate::{ServerState, validation_response};
use axum::{
    http::HeaderMap,
    response::{IntoResponse, Response},
};
pub(crate) use codeagent_plugin_authorization_and_approval::plugin::approval::decision::RuntimeDecision;
use codeagent_plugin_authorization_and_approval::plugin::approval::decision::{
    DecisionOwner, accepted, commit_runtime_decision, parse_decision, validate_runtime_decision,
};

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
    if let Err(error) = validate_runtime_decision(input) {
        return error.into_response();
    }
    let owner = match owner::decision_owner(state, headers, &input.approval_id, actual_listener) {
        Ok(owner) => owner,
        Err(error) => return error.into_response(),
    };
    let owner = owner.map(|owner| DecisionOwner {
        subject: owner.subject,
        device: owner.device,
    });
    let backend = StandaloneApprovalBackend(state.clone());
    let result = commit_runtime_decision(
        &backend,
        &input.approval_id,
        input,
        decision,
        owner.as_ref(),
        expected_session,
    );
    accepted(result.map(|()| input.approval_id.clone()))
}
