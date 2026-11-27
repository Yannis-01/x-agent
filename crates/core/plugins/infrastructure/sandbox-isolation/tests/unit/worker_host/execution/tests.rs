use super::*;
use crate::worker_host::*;

fn executor() -> Executor {
    Executor::new(
        "executor-launch-nonce",
        "plugin.tool",
        "1.0.0",
        "codeagent.v1.worker",
        vec!["invoke".into()],
        ResourceLimits {
            max_concurrency: 1,
            max_fuel: 100,
            max_deadline_ms: 1_000,
        },
    )
    .unwrap()
}

fn request(id: &str) -> InvokeRequest {
    InvokeRequest {
        request_id: id.into(),
        trace_id: "trace-1".into(),
        capability: "tool.echo".into(),
        input: "{}".into(),
        deadline_ms: 100,
        idempotency_key: format!("idem-{id}"),
    }
}

#[test]
fn executor_handshakes_and_completes_invocation() {
    let mut executor = executor();
    executor.handshake("hs-1", "digest").unwrap();
    assert_eq!(executor.state(), HostState::Ready);
    assert_eq!(
        executor.invoke(&request("invoke-1")).unwrap().status,
        InvokeStatus::Accepted
    );
    let response = executor
        .complete(
            "invoke-1",
            "done",
            SideEffectState::Completed,
            Usage::default(),
        )
        .unwrap();
    assert_eq!(response.status, InvokeStatus::Completed);
    assert_eq!(response.side_effect_state, SideEffectState::Completed);
}

#[test]
fn cancellation_preserves_unknown_side_effect_semantics() {
    let mut executor = executor();
    executor.handshake("hs-1", "digest").unwrap();
    executor.invoke(&request("invoke-1")).unwrap();
    let response = executor
        .cancel(CancelRequest {
            request_id: "cancel-1".into(),
            target_request_id: "invoke-1".into(),
            reason: "timeout".into(),
        })
        .unwrap();
    assert_eq!(response.side_effect_state, SideEffectState::OutcomeUnknown);
}

#[test]
fn executor_rejects_invocation_before_handshake_and_after_shutdown() {
    let mut executor = executor();
    assert!(matches!(
        executor.invoke(&request("invoke-1")),
        Err(ExecutorError::Host(HostError::InvalidState(
            HostState::AwaitingHandshake
        )))
    ));
    executor.handshake("hs-1", "digest").unwrap();
    executor
        .shutdown(ShutdownRequest {
            request_id: "shutdown-1".into(),
            deadline_ms: 100,
            force: true,
        })
        .unwrap();
    assert!(matches!(
        executor.invoke(&request("invoke-2")),
        Err(ExecutorError::Host(HostError::InvalidState(
            HostState::Stopped
        )))
    ));
}

#[test]
fn executor_reports_unconfirmed_calls_on_forced_shutdown() {
    let mut executor = executor();
    executor.handshake("hs-1", "digest").unwrap();
    executor.invoke(&request("invoke-1")).unwrap();
    let report = executor
        .shutdown(ShutdownRequest {
            request_id: "shutdown-1".into(),
            deadline_ms: 100,
            force: true,
        })
        .unwrap();
    assert_eq!(report.state, HostState::Stopped);
    assert_eq!(report.interrupted.len(), 1);
    assert_eq!(report.interrupted[0].request_id, "invoke-1");
    assert_eq!(
        report.interrupted[0].side_effect_state,
        SideEffectState::OutcomeUnknown
    );
}

#[test]
fn transport_can_distinguish_repeated_admission_from_a_new_dispatch() {
    let mut executor = executor();
    executor.handshake("hs-1", "digest").unwrap();
    let input = request("invoke-1");
    assert!(matches!(
        executor.admit(&input).unwrap(),
        InvocationAdmission::New(_)
    ));
    assert!(matches!(
        executor.admit(&input).unwrap(),
        InvocationAdmission::Existing(_)
    ));
    assert_eq!(executor.health().active_invocations, 1);
}

#[test]
fn executor_exposes_the_host_timer_and_probe_result() {
    let mut executor = executor();
    executor.handshake("hs-1", "digest").unwrap();
    assert!(
        executor
            .record_probe(ProbeOutcome::Degraded)
            .unwrap()
            .is_empty()
    );
    assert_eq!(executor.health().status, HealthStatus::Degraded);
    let now = std::time::Instant::now();
    executor.invoke_at(&request("invoke-1"), now).unwrap();
    let deadline = now + std::time::Duration::from_millis(100);
    assert_eq!(executor.next_deadline(), Some(deadline));
    let interrupted = executor.poll_deadlines_at(deadline);
    assert_eq!(
        interrupted[0].reason,
        InterruptionReason::InvocationDeadline
    );
    assert_eq!(executor.health().active_invocations, 0);
}

#[test]
fn worker_handshake_requires_the_verified_capability_digest_and_identity() {
    let mut executor = executor();
    let request = HandshakeRequest {
        request_id: "hs-1".into(),
        launch_nonce: "executor-launch-nonce".into(),
        plugin_id: "plugin.tool".into(),
        plugin_version: "1.0.0".into(),
        host_api_range: "codeagent.v1.worker".into(),
        protocol_version: "codeagent.v1.worker".into(),
        capability_digest: "digest".into(),
    };
    for invalid in [
        HandshakeRequest {
            plugin_id: "plugin.other".into(),
            ..request.clone()
        },
        HandshakeRequest {
            plugin_version: "2.0.0".into(),
            ..request.clone()
        },
        HandshakeRequest {
            capability_digest: "other-digest".into(),
            ..request.clone()
        },
    ] {
        assert!(matches!(
            executor.handshake_worker(invalid, "digest"),
            Err(ExecutorError::Host(HostError::InvalidHandshake))
        ));
        assert_eq!(executor.state(), HostState::AwaitingHandshake);
    }
    executor.handshake_worker(request, "digest").unwrap();
    assert_eq!(executor.state(), HostState::Ready);
}
