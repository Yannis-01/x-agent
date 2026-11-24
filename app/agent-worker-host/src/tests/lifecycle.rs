//! Worker 健康、调用期限和排空测试使用可控的单调时钟。

use super::*;
use std::time::{Duration, Instant};

fn shutdown(force: bool, deadline_ms: u64) -> ShutdownRequest {
    ShutdownRequest {
        request_id: "shutdown-1".into(),
        deadline_ms,
        force,
    }
}

#[test]
fn cancelling_last_lease_finishes_draining() {
    let mut host = controller();
    host.handshake(handshake()).unwrap();
    host.invoke(&invoke("i-1")).unwrap();
    host.shutdown(shutdown(false, 500)).unwrap();
    assert_eq!(
        host.invoke(&invoke("i-2")),
        Err(HostError::InvalidState(HostState::Draining))
    );
    host.cancel(CancelRequest {
        request_id: "c-1".into(),
        target_request_id: "i-1".into(),
        reason: "user".into(),
    })
    .unwrap();
    assert_eq!(host.state(), HostState::Stopped);
    assert_eq!(host.next_deadline(), None);
}

#[test]
fn deadline_expires_at_boundary_and_releases_slot_without_claiming_success() {
    let now = Instant::now();
    let deadline = now + Duration::from_millis(100);
    let mut host = controller();
    host.handshake(handshake()).unwrap();
    host.invoke_at(&invoke("i-1"), now).unwrap();
    assert_eq!(host.next_deadline(), Some(deadline));
    assert!(
        host.poll_deadlines_at(deadline - Duration::from_millis(1))
            .is_empty()
    );
    assert_eq!(
        host.complete_at(
            "i-1",
            "late".into(),
            SideEffectState::Completed,
            Usage::default(),
            deadline
        ),
        Err(HostError::DeadlineExpired)
    );
    let interrupted = host.poll_deadlines_at(deadline);
    assert_eq!(interrupted.len(), 1);
    assert_eq!(interrupted[0].request_id, "i-1");
    assert_eq!(interrupted[0].idempotency_key, "idem-i-1");
    assert_eq!(
        interrupted[0].reason,
        InterruptionReason::InvocationDeadline
    );
    assert_eq!(
        interrupted[0].side_effect_state,
        SideEffectState::OutcomeUnknown
    );
    assert!(host.poll_deadlines_at(deadline).is_empty());
    assert_eq!(host.health().active_invocations, 0);
    host.invoke_at(&invoke("i-2"), deadline).unwrap();
}

#[test]
fn retry_does_not_extend_original_invocation_deadline_and_binds_capability() {
    let now = Instant::now();
    let mut host = controller();
    host.handshake(handshake()).unwrap();
    host.invoke_at(&invoke("i-1"), now).unwrap();
    let later = now + Duration::from_millis(80);
    assert_eq!(
        host.invoke_at(
            &InvokeRequest {
                capability: "tool.other".into(),
                ..invoke("i-1")
            },
            later
        ),
        Err(HostError::InvocationConflict)
    );
    host.invoke_at(&invoke("i-1"), later).unwrap();
    assert_eq!(host.next_deadline(), Some(now + Duration::from_millis(100)));
}

#[test]
fn drain_retry_does_not_extend_deadline_and_reports_interrupted_lease() {
    let now = Instant::now();
    let mut host = controller();
    host.handshake(handshake()).unwrap();
    host.invoke_at(&invoke("i-1"), now).unwrap();
    let first = host.shutdown_at(shutdown(false, 50), now).unwrap();
    assert_eq!(first.state, HostState::Draining);
    assert_eq!(first.active_invocations, 1);
    host.shutdown_at(shutdown(false, 400), now + Duration::from_millis(25))
        .unwrap();
    let deadline = now + Duration::from_millis(50);
    assert_eq!(host.next_deadline(), Some(deadline));
    let interrupted = host.poll_deadlines_at(deadline);
    assert_eq!(interrupted.len(), 1);
    assert_eq!(interrupted[0].reason, InterruptionReason::DrainDeadline);
    assert_eq!(
        interrupted[0].side_effect_state,
        SideEffectState::OutcomeUnknown
    );
    assert_eq!(host.state(), HostState::Stopped);
    assert_eq!(host.next_deadline(), None);
}

#[test]
fn forced_shutdown_returns_unconfirmed_calls_once() {
    let mut host = controller();
    host.handshake(handshake()).unwrap();
    host.invoke(&invoke("i-1")).unwrap();
    let report = host.shutdown(shutdown(true, 500)).unwrap();
    assert_eq!(report.state, HostState::Stopped);
    assert_eq!(report.active_invocations, 0);
    assert_eq!(
        report.interrupted[0].reason,
        InterruptionReason::ForcedShutdown
    );
    assert_eq!(
        report.interrupted[0].side_effect_state,
        SideEffectState::OutcomeUnknown
    );
    assert!(
        host.shutdown(shutdown(true, 500))
            .unwrap()
            .interrupted
            .is_empty()
    );
}

#[test]
fn health_probe_transitions_and_unhealthy_reports_unconfirmed_calls() {
    let mut host = controller();
    host.handshake(handshake()).unwrap();
    host.record_probe(ProbeOutcome::Degraded).unwrap();
    assert_eq!(host.health().status, HealthStatus::Degraded);
    host.record_probe(ProbeOutcome::Healthy).unwrap();
    assert_eq!(host.health().status, HealthStatus::Healthy);
    host.invoke(&invoke("i-1")).unwrap();
    let interrupted = host.record_probe(ProbeOutcome::Unhealthy).unwrap();
    assert_eq!(host.health().status, HealthStatus::Unhealthy);
    assert_eq!(interrupted[0].reason, InterruptionReason::WorkerFailed);
    assert_eq!(
        interrupted[0].side_effect_state,
        SideEffectState::OutcomeUnknown
    );
    assert_eq!(
        host.invoke(&invoke("i-2")),
        Err(HostError::InvalidState(HostState::Failed))
    );
    assert_eq!(
        host.record_probe(ProbeOutcome::Healthy),
        Err(HostError::InvalidState(HostState::Failed))
    );
}

#[test]
fn diagnostic_output_omits_launch_nonce_and_invocation_input() {
    let mut host = controller();
    assert!(!format!("{host:?}").contains("nonce-1"));
    host.handshake(handshake()).unwrap();
    host.invoke(&InvokeRequest {
        input: "private invocation payload".into(),
        ..invoke("i-1")
    })
    .unwrap();
    let debug = format!("{host:?}");
    assert!(!debug.contains("private invocation payload"));
    assert!(!debug.contains("idem-i-1"));
}
