//! Resolve the host's trusted identity for session approval decisions.

use super::{StandaloneApprovalBackend, owner};
use crate::ServerState;
use axum::{http::HeaderMap, response::Response};
pub(crate) use codeagent_plugin_authorization_and_approval::plugin::approval::decision::RuntimeDecision;
use codeagent_plugin_authorization_and_approval::plugin::approval::decision::execute_linked_decision;

pub(crate) fn execute(
    state: &ServerState,
    headers: &HeaderMap,
    input: &RuntimeDecision,
    expected_approval: Option<&str>,
    expected_session: Option<&str>,
    actual_listener: bool,
) -> Response {
    execute_linked_decision(
        &StandaloneApprovalBackend(state.clone()),
        input,
        expected_approval,
        expected_session,
        |approval_id| owner::decision_owner(state, headers, approval_id, actual_listener),
    )
}
