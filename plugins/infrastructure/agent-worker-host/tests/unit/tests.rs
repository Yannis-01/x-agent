use super::*;

#[path = "tests/lifecycle.rs"]
mod lifecycle;

fn handshake() -> HandshakeRequest {
    HandshakeRequest {
        request_id: "hs-1".into(),
        launch_nonce: "nonce-1".into(),
        plugin_id: "plugin.tool".into(),
        plugin_version: "1.0.0".into(),
        host_api_range: ">=1 <2".into(),
        protocol_version: "codeagent.v1.worker".into(),
        capability_digest: "digest".into(),
    }
}

fn controller() -> HostController {
    HostController::new(
        "nonce-1",
        "codeagent.v1.worker",
        vec!["health".into(), "invoke".into()],
        ResourceLimits {
            max_concurrency: 1,
            max_fuel: 100,
            max_deadline_ms: 1_000,
        },
    )
}

fn invoke(id: &str) -> InvokeRequest {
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
fn handshake_accepts_nonce_once_and_exposes_capabilities() {
    let mut host = controller();
    let response = host.handshake(handshake()).unwrap();
    assert!(response.accepted);
    assert_eq!(response.capabilities, vec!["health", "invoke"]);
    assert_eq!(host.state(), HostState::Ready);
    assert_eq!(
        host.handshake(handshake()),
        Err(HostError::InvalidHandshake)
    );
}

#[test]
fn invoke_enforces_deadline_and_concurrency_limits() {
    let mut host = controller();
    host.handshake(handshake()).unwrap();
    assert_eq!(
        host.invoke(&InvokeRequest {
            deadline_ms: 2_000,
            ..invoke("i-1")
        }),
        Err(HostError::DeadlineExceeded)
    );
    assert_eq!(
        host.invoke(&invoke("i-1")).unwrap().status,
        InvokeStatus::Accepted
    );
    assert_eq!(
        host.invoke(&invoke("i-2")),
        Err(HostError::ConcurrencyExhausted)
    );
    assert_eq!(
        host.invoke(&invoke("i-1")).unwrap().status,
        InvokeStatus::Accepted
    );
    assert_eq!(
        host.invoke(&InvokeRequest {
            input: "different".into(),
            ..invoke("i-1")
        }),
        Err(HostError::InvocationConflict)
    );
    assert_eq!(
        host.invoke(&InvokeRequest {
            idempotency_key: "different-key".into(),
            ..invoke("i-1")
        }),
        Err(HostError::InvocationConflict)
    );
}

#[test]
fn cancel_marks_unknown_side_effect_and_releases_slot() {
    let mut host = controller();
    host.handshake(handshake()).unwrap();
    host.invoke(&invoke("i-1")).unwrap();
    let response = host
        .cancel(CancelRequest {
            request_id: "cancel-1".into(),
            target_request_id: "i-1".into(),
            reason: "user".into(),
        })
        .unwrap();
    assert_eq!(response.status, InvokeStatus::Cancelled);
    assert_eq!(response.side_effect_state, SideEffectState::OutcomeUnknown);
    assert_eq!(host.health().active_invocations, 0);
}

#[test]
fn cancel_rejects_empty_control_fields() {
    let mut host = controller();
    host.handshake(handshake()).unwrap();
    assert_eq!(
        host.cancel(CancelRequest {
            request_id: "".into(),
            target_request_id: "i-1".into(),
            reason: "user".into(),
        }),
        Err(HostError::InvalidCancelField("request_id"))
    );
}

#[test]
fn health_and_shutdown_drain_or_force_active_calls() {
    let mut host = controller();
    assert_eq!(host.health().status, HealthStatus::Starting);
    host.handshake(handshake()).unwrap();
    host.invoke(&invoke("i-1")).unwrap();
    host.shutdown(ShutdownRequest {
        request_id: "shutdown-1".into(),
        deadline_ms: 500,
        force: false,
    })
    .unwrap();
    assert_eq!(host.state(), HostState::Draining);
    assert_eq!(host.health().status, HealthStatus::Draining);
    host.complete(
        "i-1",
        "done".into(),
        SideEffectState::Completed,
        Usage::default(),
    )
    .unwrap();
    assert_eq!(host.state(), HostState::Stopped);
}

#[test]
fn shutdown_requires_request_identity() {
    let mut host = controller();
    assert_eq!(
        host.shutdown(ShutdownRequest {
            request_id: String::new(),
            deadline_ms: 1,
            force: false,
        }),
        Err(HostError::InvalidShutdownField)
    );
}
