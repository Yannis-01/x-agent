use super::*;
use crate::worker_host::{
    ResourceLimits,
    rpc::{LocalWorkerHost, ReadOnlyWorker, WorkerReadError},
};
use std::{
    future::pending,
    time::{SystemTime, UNIX_EPOCH},
};
use tokio::sync::Notify;

#[path = "tests/stream_rpc.rs"]
mod stream_rpc;

struct TestWorker {
    entered: Arc<Notify>,
}

#[tonic::async_trait]
impl ReadOnlyWorker for TestWorker {
    async fn invoke(&self, _: &str, input: Vec<u8>) -> Result<Vec<u8>, WorkerReadError> {
        if input == b"hold" {
            self.entered.notify_one();
            return pending().await;
        }
        if input.len() > MAX_TEXT_BYTES {
            return Ok(b"large request accepted".to_vec());
        }
        Ok(input.to_ascii_uppercase())
    }
}

#[tokio::test]
async fn model_input_budget_does_not_widen_tool_requests() {
    let input = vec![b'x'; 400 * 1024];
    for model in [false, true] {
        let host = LocalWorkerHost::new(
            config(),
            TestWorker {
                entered: Arc::new(Notify::new()),
            },
            |_| {},
        )
        .unwrap();
        let (caller, callee) = tokio::io::duplex(32 * 1024);
        let peer = tokio::spawn(host.serve(LocalWorkerIo::in_process(callee), pending()));
        let io = LocalWorkerIo::in_process(caller);
        let deadline = Duration::from_secs(2);
        let remote = if model {
            ReadOnlyRemote::connect_model(io, &config(), deadline)
                .await
                .unwrap()
        } else {
            ReadOnlyRemote::connect(io, &config(), deadline)
                .await
                .unwrap()
        };
        let result = remote
            .invoke(
                request("bounded-input", &input),
                Instant::now() + deadline,
                pending(),
            )
            .await;
        if model {
            assert_eq!(result, Ok("large request accepted".into()));
        } else {
            assert_eq!(result, Err(RemoteError::ResourceExhausted));
        }
        drop(remote);
        peer.await.unwrap().unwrap();
    }
}

fn config() -> WorkerRpcConfig {
    WorkerRpcConfig {
        launch_nonce: vec![7; 32],
        plugin_id: "fixture.worker".into(),
        plugin_version: "1.0.0".into(),
        host_api_range: "^1".into(),
        protocol_version: "codeagent.v1.worker".into(),
        capability_digest: "ab".repeat(32),
        capabilities: vec!["uppercase".into()],
        limits: ResourceLimits {
            max_concurrency: 1,
            max_fuel: 1000,
            max_deadline_ms: 2000,
        },
    }
}

fn request(id: &str, input: &[u8]) -> wire::InvokeRequest {
    wire::InvokeRequest {
        request_id: id.into(),
        trace_id: "trace".into(),
        session_id: "session".into(),
        turn_id: "turn".into(),
        capability: "uppercase".into(),
        input: input.to_vec(),
        deadline_unix_ms: (SystemTime::now().duration_since(UNIX_EPOCH).unwrap()
            + Duration::from_secs(2))
        .as_millis() as i64,
        cancellation_token: format!("token-{id}"),
        idempotency_key: format!("idem-{id}"),
        subject_id: Some("owner".into()),
        workspace_id: Some("workspace".into()),
    }
}

#[tokio::test]
async fn ambiguous_cancel_reply_fences_the_worker_before_releasing_capacity() {
    let entered = Arc::new(Notify::new());
    let host = LocalWorkerHost::new(
        config(),
        TestWorker {
            entered: entered.clone(),
        },
        |_| {},
    )
    .unwrap();
    let (caller, callee) = tokio::io::duplex(32 * 1024);
    let peer = tokio::spawn(host.serve(LocalWorkerIo::in_process(callee), pending()));
    let remote = ReadOnlyRemote::connect(
        LocalWorkerIo::in_process(caller),
        &config(),
        Duration::from_secs(2),
    )
    .await
    .unwrap();
    let limit = || Instant::now() + Duration::from_secs(2);
    assert_eq!(
        remote
            .invoke(request("ambiguous", b"hold"), limit(), entered.notified())
            .await,
        Err(RemoteError::Cancelled)
    );
    assert_eq!(
        remote
            .invoke(request("must-not-dispatch", b"abc"), limit(), pending())
            .await,
        Err(RemoteError::Unavailable)
    );
    drop(remote);
    peer.await.unwrap().unwrap();
}

#[tokio::test]
async fn outbound_invokes_authenticated_peer_and_fences_an_aborted_call_without_confirmation() {
    let entered = Arc::new(Notify::new());
    let host = LocalWorkerHost::new(
        config(),
        TestWorker {
            entered: entered.clone(),
        },
        |_| {},
    )
    .unwrap();
    let (caller, callee) = tokio::io::duplex(32 * 1024);
    let peer = tokio::spawn(host.serve(LocalWorkerIo::in_process(callee), pending()));
    let remote = ReadOnlyRemote::connect(
        LocalWorkerIo::in_process(caller),
        &config(),
        Duration::from_secs(2),
    )
    .await
    .unwrap();
    assert_eq!(remote.active_calls(), Some(0));
    let limit = || Instant::now() + Duration::from_secs(2);
    assert_eq!(
        remote
            .invoke(request("before-dispatch", b"abc"), limit(), async {})
            .await,
        Err(RemoteError::Cancelled)
    );
    assert_eq!(
        remote
            .invoke(request("success", b"abc"), limit(), pending())
            .await,
        Ok("ABC".into())
    );
    let guarded = remote.clone();
    let task = tokio::spawn(async move {
        guarded
            .invoke(request("aborted", b"hold"), limit(), pending())
            .await
    });
    entered.notified().await;
    assert_eq!(remote.active_calls(), Some(1));
    task.abort();
    assert!(task.await.unwrap_err().is_cancelled());
    timeout(Duration::from_secs(1), remote.wait_until_unavailable())
        .await
        .unwrap();
    assert_eq!(remote.active_calls(), None);
    let fault = remote.last_fault().unwrap();
    assert_eq!(
        fault.code,
        crate::worker_host::WorkerFaultCode::InvalidReply
    );
    assert_eq!(fault.origin, crate::worker_host::WorkerFaultOrigin::Host);
    assert_eq!(
        remote
            .invoke(request("after-abort", b"ghi"), limit(), pending())
            .await,
        Err(RemoteError::Unavailable)
    );
    drop(remote);
    peer.await.unwrap().unwrap();
}

#[test]
fn malformed_output_is_never_forwarded() {
    let completed = || wire::InvokeResponse {
        request_id: "request".into(),
        status: "completed".into(),
        side_effect_state: "None".into(),
        output: b"safe text".to_vec(),
        ..Default::default()
    };
    let mut malformed = completed();
    malformed.request_id = "other".into();
    assert_eq!(
        decode_reply("request", malformed),
        Err(RemoteError::InvalidReply)
    );
    let mut malformed = completed();
    malformed.side_effect_state = "OutcomeUnknown".into();
    assert_eq!(
        decode_reply("request", malformed),
        Err(RemoteError::InvalidReply)
    );
    let mut malformed = completed();
    malformed.output = vec![0xff];
    assert_eq!(
        decode_reply("request", malformed),
        Err(RemoteError::InvalidReply)
    );
    let mut malformed = completed();
    malformed.output = vec![b'x'; MAX_TEXT_BYTES + 1];
    assert_eq!(
        decode_reply("request", malformed),
        Err(RemoteError::ResourceExhausted)
    );
}

#[tokio::test]
async fn validated_unary_records_exactly_one_failure_for_invalid_body() {
    let host = LocalWorkerHost::new(
        config(),
        TestWorker {
            entered: Arc::new(Notify::new()),
        },
        |_| {},
    )
    .unwrap();
    let (caller, callee) = tokio::io::duplex(32 * 1024);
    let peer = tokio::spawn(host.serve(LocalWorkerIo::in_process(callee), pending()));
    let remote = ReadOnlyRemote::connect_monitored(
        LocalWorkerIo::in_process(caller),
        &config(),
        Duration::from_secs(2),
        RemoteHealthConfig {
            policy: Default::default(),
            probe_timeout: Duration::from_secs(1),
        },
        false,
    )
    .await
    .unwrap();
    let limit = || Instant::now() + Duration::from_secs(2);
    let validate = |output: String| output.parse::<u32>().map_err(|_| RemoteError::InvalidReply);

    assert_eq!(
        remote
            .invoke_validated(request("valid-body", b"42"), limit(), pending(), validate)
            .await,
        Ok(42)
    );
    let report = remote.health_report().unwrap();
    assert_eq!((report.samples, report.error_rate), (1, 0.0));

    let caller = remote.clone();
    let invalid = tokio::spawn(async move {
        caller
            .invoke_validated(
                request("invalid-body", b"abc"),
                limit(),
                pending(),
                validate,
            )
            .await
    });
    assert_eq!(invalid.await.unwrap(), Err(RemoteError::InvalidReply));
    let report = remote.health_report().unwrap();
    assert_eq!((report.samples, report.error_rate), (2, 0.5));
    assert_eq!(
        report.breaker,
        codeagent_plugin_extension_management::RuntimeBreakerState::Open
    );
    assert_eq!(
        remote.last_fault().unwrap().code,
        WorkerFaultCode::InvalidReply
    );
    assert_eq!(remote.active_calls(), Some(0));
    drop(remote);
    peer.await.unwrap().unwrap();
}
