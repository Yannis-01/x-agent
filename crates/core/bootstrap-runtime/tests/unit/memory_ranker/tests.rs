use super::{indices, request};
use codeagent_plugin_memory_management::MemoryCandidate;
use core_contracts::CallContext;
use serde_json::json;
use std::time::{Duration, Instant};

fn context() -> CallContext {
    let mut context = CallContext::new(
        "internal-request".into(),
        "internal-trace".into(),
        Instant::now() + Duration::from_secs(5),
        "private-subject".into(),
    );
    context.workspace_id = Some("private-workspace".into());
    context.session_id = Some("private-session".into());
    context.turn_id = Some("private-turn".into());
    context.idempotency_key = Some("private-key".into());
    context
}

fn candidate() -> MemoryCandidate {
    MemoryCandidate {
        reference_id: "private-reference".into(),
        session_id: Some("private-source-session".into()),
        source_type: "private-source-type".into(),
        snippet: "可见摘要".into(),
        rank: 1.0,
    }
}

#[test]
fn ranker_wire_minimizes_context_and_generates_an_opaque_cancellation_token() {
    let context = context();
    let hits = [candidate()];
    let invoke = request(&context, "用户查询", &hits, true).unwrap();
    let next = request(&context, "用户查询", &hits, true).unwrap();
    assert_eq!(invoke.capability, "memory.rank");
    assert_ne!(invoke.request_id, next.request_id);
    assert!(!invoke.cancellation_token.is_empty());
    assert_ne!(invoke.cancellation_token, next.cancellation_token);
    assert!(invoke.deadline_unix_ms > 0);
    assert!(invoke.trace_id.is_empty());
    assert!(invoke.session_id.is_empty());
    assert!(invoke.turn_id.is_empty());
    assert!(invoke.idempotency_key.is_empty());
    assert_eq!(invoke.workspace_id, None);
    assert_eq!(invoke.subject_id, None);
    assert_eq!(
        serde_json::from_slice::<serde_json::Value>(&invoke.input).unwrap(),
        json!({"query": "用户查询", "snippets": ["可见摘要"]})
    );
}

#[test]
fn wasi_ranker_retains_the_published_v1_envelope_without_a_worker_token() {
    let invocation = request(&context(), "query", &[candidate()], false).unwrap();
    assert!(invocation.cancellation_token.is_empty());
    assert_eq!(invocation.capability, "memory.rank");
    assert!(invocation.request_id.starts_with("memory-rank-"));
}

#[test]
fn ranker_does_not_dispatch_cancelled_expired_or_empty_input() {
    let mut context = context();
    let hits = [candidate()];
    assert!(request(&context, "query", &[], true).is_none());
    let deadline = context.deadline;
    context.deadline = Instant::now() - Duration::from_millis(1);
    assert!(request(&context, "query", &hits, true).is_none());
    context.deadline = deadline;
    context.cancellation_token.cancel();
    assert!(request(&context, "query", &hits, true).is_none());
}

#[test]
fn ranker_replies_preserve_selection_order_and_reject_invalid_indices() {
    assert_eq!(indices(br#"{"indices":[1,0]}"#, 2), Some(vec![1, 0]));
    assert_eq!(indices(br#"{"indices":[]}"#, 2), Some(Vec::new()));
    for payload in [
        br#"{"indices":[0,0]}"#.as_slice(),
        br#"{"indices":[2]}"#,
        br#"{"indices":[-1]}"#,
        br#"{"indices":[0],"document":"inserted"}"#,
        br#"{"indices":[0],"indices":[1]}"#,
        b"invalid JSON",
    ] {
        assert!(indices(payload, 2).is_none());
    }
    let mut oversized = br#"{"indices":[0]}"#.to_vec();
    oversized.resize(129, b' ');
    assert!(indices(&oversized, 2).is_none());
}
