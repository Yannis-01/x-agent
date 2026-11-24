//! 验证独立调用标识和只读结果约束。

use super::*;
use agent_contracts::{RequestId, SessionId, SubjectId, TraceId, TurnId, WorkspaceId};
use agent_worker_protocol::worker::InvokeResponse;
use std::time::{Duration, Instant};

#[path = "tests/policy.rs"]
mod policy;

#[test]
fn repeated_tool_invocations_share_the_turn_trace_but_have_distinct_request_ids() {
    let mut context = CallContext::new(
        RequestId::from("request"),
        TraceId::from("trace"),
        Instant::now() + Duration::from_secs(5),
        SubjectId::from("local-user"),
    );
    context.session_id = Some(SessionId::from("session"));
    context.turn_id = Some(TurnId::from("turn"));
    context.workspace_id = Some(WorkspaceId::from("workspace"));
    let call = TextToolCall {
        call_id: "call-id".into(),
        operation: TextOperation::Uppercase,
        text: "text".into(),
    };
    let first = call_envelope(&call, &context, "uppercase").unwrap();
    let second = call_envelope(&call, &context, "uppercase").unwrap();
    assert_ne!(first.request_id, second.request_id);
    assert_ne!(first.cancellation_token, second.cancellation_token);
    assert_eq!(first.trace_id, second.trace_id);
    assert_eq!(first.turn_id, second.turn_id);
}

#[test]
fn rejects_responses_from_a_different_invocation_and_non_read_only_claims() {
    let mut response = InvokeResponse {
        request_id: "expected".into(),
        status: "completed".into(),
        side_effect_state: "None".into(),
        output: b"reply".to_vec(),
        ..Default::default()
    };
    assert!(matches!(
        parse_result("expected", &response.encode_to_vec()),
        Ok(TextToolOutcome::Completed(result)) if result == "reply"
    ));
    assert!(parse_result("different", &response.encode_to_vec()).is_err());
    response.side_effect_state = "Completed".into();
    assert!(parse_result("expected", &response.encode_to_vec()).is_err());
}
