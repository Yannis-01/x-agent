//! 在同一条本机双工连接上验证实际 gRPC 鉴权和调用状态。

use super::*;
use external_wire::worker::{self as wire, worker_client::WorkerClient};
use hyper_util::rt::TokioIo;
use std::{
    io,
    sync::{Arc, Mutex},
    time::{Duration, SystemTime, UNIX_EPOCH},
};
use tokio::sync::{Notify, oneshot};
use tonic::{Code, transport::Endpoint};
use tower::service_fn;

#[path = "tests/health.rs"]
mod health;
#[path = "tests/readiness.rs"]
mod readiness;
#[path = "tests/shutdown_transport.rs"]
mod shutdown_transport;

#[derive(Default)]
struct ReadOnlyFixture {
    entered: Notify,
    release: Notify,
}

#[tonic::async_trait]
impl ReadOnlyWorker for ReadOnlyFixture {
    async fn invoke(&self, _: &str, input: Vec<u8>) -> Result<Vec<u8>, WorkerReadError> {
        if input == b"wait" {
            self.entered.notify_one();
            std::future::pending().await
        }
        if input == b"hold" {
            self.entered.notify_one();
            self.release.notified().await;
        }
        assert_ne!(input, b"panic", "fixture backend failure");
        Ok(input)
    }
}

#[tokio::test]
async fn failed_backend_task_releases_the_lease_and_reports_uncertain_outcome() {
    let interruptions = Arc::new(Mutex::new(Vec::new()));
    let observed = interruptions.clone();
    let host = LocalWorkerHost::new(
        expected(),
        Arc::new(ReadOnlyFixture::default()),
        move |effect| {
            observed.lock().unwrap().push(effect);
        },
    )
    .unwrap();
    let (client_io, server_io) = tokio::io::duplex(16 * 1024);
    let task =
        tokio::spawn(host.serve(LocalWorkerIo::in_process(server_io), std::future::pending()));
    let mut client = connect(client_io).await;
    client.handshake(handshake()).await.unwrap();
    let response = client
        .invoke(invocation("backend-failed", b"panic"))
        .await
        .unwrap()
        .into_inner();
    assert_eq!(response.side_effect_state, "OutcomeUnknown");
    let health = client
        .health(wire::HealthRequest {
            request_id: "after-failure".into(),
        })
        .await
        .unwrap()
        .into_inner();
    assert_eq!(health.resource_usage.unwrap().active_calls, 0);
    {
        let records = interruptions.lock().unwrap();
        assert_eq!(records.len(), 1);
        assert_eq!(records[0].request_id, "backend-failed");
        assert_eq!(
            records[0].reason,
            crate::worker_host::InterruptionReason::WorkerFailed
        );
    }
    drop(client);
    task.await.unwrap().unwrap();
}

#[tokio::test]
async fn unresponsive_local_peer_cannot_hold_the_connection_past_handshake_deadline() {
    let host =
        LocalWorkerHost::new(expected(), Arc::new(ReadOnlyFixture::default()), |_| {}).unwrap();
    let readiness = host.readiness();
    let (_silent_peer, server_io) = tokio::io::duplex(1024);
    let task = tokio::spawn(transport::serve(
        host.rpc,
        LocalWorkerIo::in_process(server_io),
        std::future::pending(),
        Duration::from_millis(30),
        None,
        None,
    ));
    tokio::time::timeout(Duration::from_millis(500), task)
        .await
        .expect("silent peer held the Worker connection open")
        .unwrap()
        .unwrap();
    assert_eq!(*readiness.borrow(), WorkerReadiness::HandshakeTimedOut);
}

#[tokio::test]
async fn withdrawing_one_rpc_does_not_orphan_the_business_invocation() {
    let fixture = Arc::new(ReadOnlyFixture::default());
    let (client_io, server_io) = tokio::io::duplex(16 * 1024);
    let host = LocalWorkerHost::new(expected(), fixture.clone(), |_| {}).unwrap();
    let observed = host.health_observation();
    assert_eq!(observed.active_calls(), None);
    let task =
        tokio::spawn(host.serve(LocalWorkerIo::in_process(server_io), std::future::pending()));
    let mut client = connect(client_io).await;
    client.handshake(handshake()).await.unwrap();
    assert_eq!(observed.active_calls(), Some(0));
    let mut detached = client.clone();
    let original = invocation("dropped-rpc", b"hold");
    let sent = original.clone();
    let executing = tokio::spawn(async move { detached.invoke(sent).await });
    fixture.entered.notified().await;
    assert_eq!(observed.active_calls(), Some(1));
    executing.abort();
    assert!(executing.await.unwrap_err().is_cancelled());
    // 发送同连接上的请求，等待传输处理前一个 HTTP/2 stream 的撤回。
    assert_eq!(
        client.invoke(original).await.unwrap().into_inner().status,
        "accepted"
    );
    fixture.release.notify_one();
    tokio::time::timeout(Duration::from_millis(500), async {
        loop {
            let health = client
                .health(wire::HealthRequest {
                    request_id: "post-drop".into(),
                })
                .await
                .unwrap()
                .into_inner();
            if health.resource_usage.unwrap().active_calls == 0 {
                break;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .expect("the withdrawn stream orphaned its active lease");
    assert_eq!(observed.active_calls(), Some(0));
    drop(client);
    task.await.unwrap().unwrap();
}

#[tokio::test]
async fn cancellation_token_cannot_be_rebound_after_the_original_call_completes() {
    let (client_io, server_io) = tokio::io::duplex(16 * 1024);
    let host =
        LocalWorkerHost::new(expected(), Arc::new(ReadOnlyFixture::default()), |_| {}).unwrap();
    let task =
        tokio::spawn(host.serve(LocalWorkerIo::in_process(server_io), std::future::pending()));
    let mut client = connect(client_io).await;
    client.handshake(handshake()).await.unwrap();
    let original = invocation("original", b"complete");
    let token = original.cancellation_token.clone();
    client.invoke(original).await.unwrap();
    let mut next = invocation("different", b"complete");
    next.cancellation_token = token;
    assert_eq!(
        client.invoke(next).await.unwrap_err().code(),
        Code::AlreadyExists
    );
    drop(client);
    task.await.unwrap().unwrap();
}

fn expected() -> WorkerRpcConfig {
    WorkerRpcConfig {
        launch_nonce: vec![0, 255, 13],
        plugin_id: "plugin.read".into(),
        plugin_version: "1.0.0".into(),
        host_api_range: ">=1.0.0 <2.0.0".into(),
        protocol_version: "codeagent.v1.worker".into(),
        capability_digest: "verified-digest".into(),
        capabilities: vec!["fixture.read".into()],
        limits: crate::worker_host::ResourceLimits {
            max_concurrency: 2,
            max_fuel: 10,
            max_deadline_ms: 5_000,
        },
    }
}

fn handshake() -> wire::HandshakeRequest {
    let expected = expected();
    wire::HandshakeRequest {
        plugin_id: expected.plugin_id,
        plugin_version: expected.plugin_version,
        host_api_range: expected.host_api_range,
        protocol_version: expected.protocol_version,
        capability_digest: expected.capability_digest,
        runtime_kind: "worker".into(),
        launch_nonce: expected.launch_nonce,
        request_id: Some("handshake-1".into()),
    }
}

fn invocation(id: &str, input: &[u8]) -> wire::InvokeRequest {
    wire::InvokeRequest {
        request_id: id.into(),
        trace_id: "trace-1".into(),
        session_id: "session-1".into(),
        turn_id: "turn-1".into(),
        capability: "fixture.read".into(),
        input: input.to_vec(),
        deadline_unix_ms: unix_ms() + 3_000,
        cancellation_token: format!("cancel-{id}"),
        idempotency_key: format!("idem-{id}"),
        subject_id: Some("subject-1".into()),
        workspace_id: Some("workspace-1".into()),
    }
}

fn unix_ms() -> i64 {
    i64::try_from(
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_millis(),
    )
    .unwrap()
}

async fn connect(io: tokio::io::DuplexStream) -> WorkerClient<tonic::transport::Channel> {
    WorkerClient::new(connect_channel(io).await)
}

async fn connect_channel(io: tokio::io::DuplexStream) -> tonic::transport::Channel {
    let mut io = Some(io);
    Endpoint::from_static("http://codeagent.local")
        .connect_with_connector(service_fn(move |_| {
            std::future::ready(
                io.take()
                    .map(TokioIo::new)
                    .ok_or_else(|| io::Error::other("connection closed")),
            )
        }))
        .await
        .unwrap()
}

#[tokio::test]
async fn local_rpc_binds_identity_permission_and_cancellation_token() {
    let fixture = Arc::new(ReadOnlyFixture::default());
    let (client_io, server_io) = tokio::io::duplex(16 * 1024);
    let (stop, stopped) = oneshot::channel();
    let host = LocalWorkerHost::new(expected(), fixture.clone(), |_| {}).unwrap();
    let task = tokio::spawn(host.serve(LocalWorkerIo::in_process(server_io), async {
        let _ = stopped.await;
    }));
    tokio::time::timeout(Duration::from_secs(5), async {
        let mut client = connect(client_io).await;
        let health = wire::HealthRequest {
            request_id: "health-1".into(),
        };
        assert_eq!(
            client.health(health.clone()).await.unwrap_err().code(),
            Code::Unauthenticated
        );
        let mut wrong = handshake();
        wrong.capability_digest = "wrong".into();
        assert_eq!(
            client.handshake(wrong).await.unwrap_err().code(),
            Code::Unauthenticated
        );
        let accepted = client.handshake(handshake()).await.unwrap().into_inner();
        assert!(accepted.accepted);
        assert_eq!(accepted.launch_nonce, [0, 255, 13]);
        assert_eq!(accepted.request_id.as_deref(), Some("handshake-1"));
        assert_eq!(
            client.handshake(handshake()).await.unwrap_err().code(),
            Code::Unauthenticated
        );
        let ready = client.health(health.clone()).await.unwrap().into_inner();
        assert_eq!(ready.status, "healthy");
        assert_eq!(ready.resource_usage.unwrap().active_calls, 0);

        let mut denied = invocation("deny", b"data");
        denied.capability = "unlisted".into();
        assert_eq!(
            client.invoke(denied).await.unwrap_err().code(),
            Code::PermissionDenied
        );
        let echo = client
            .invoke(invocation("echo", &[0xff, 1]))
            .await
            .unwrap()
            .into_inner();
        assert_eq!(echo.output, [0xff, 1]);
        assert_eq!(echo.side_effect_state, "None");

        let active = invocation("active", b"wait");
        let mut executing = client.clone();
        let original = active.clone();
        let pending =
            tokio::spawn(async move { executing.invoke(original).await.unwrap().into_inner() });
        fixture.entered.notified().await;
        assert_eq!(
            client
                .invoke(active.clone())
                .await
                .unwrap()
                .into_inner()
                .status,
            "accepted"
        );
        let mut conflicting = active;
        conflicting.session_id = "another".into();
        assert_eq!(
            client.invoke(conflicting).await.unwrap_err().code(),
            Code::AlreadyExists
        );
        assert_eq!(
            client
                .cancel(wire::CancelRequest {
                    request_id: "cancel-1".into(),
                    cancellation_token: "unbound-token".into(),
                    reason: "user".into()
                })
                .await
                .unwrap_err()
                .code(),
            Code::NotFound
        );
        let cancelled = client
            .cancel(wire::CancelRequest {
                request_id: "cancel-2".into(),
                cancellation_token: "cancel-active".into(),
                reason: "user".into(),
            })
            .await
            .unwrap()
            .into_inner();
        assert_eq!(cancelled.request_id, "cancel-2");
        assert_eq!(cancelled.side_effect_state, "OutcomeUnknown");
        assert_eq!(pending.await.unwrap().side_effect_state, "OutcomeUnknown");
        assert_eq!(
            client
                .health(health)
                .await
                .unwrap()
                .into_inner()
                .resource_usage
                .unwrap()
                .active_calls,
            0
        );
    })
    .await
    .unwrap();
    let _ = stop.send(());
    tokio::time::timeout(Duration::from_secs(5), task)
        .await
        .unwrap()
        .unwrap()
        .unwrap();
}

#[tokio::test]
async fn force_shutdown_reports_unconfirmed_calls_to_the_supervisor() {
    let fixture = Arc::new(ReadOnlyFixture::default());
    let interruptions = Arc::new(Mutex::new(Vec::new()));
    let observed = interruptions.clone();
    let host = LocalWorkerHost::new(expected(), fixture.clone(), move |effect| {
        observed.lock().unwrap().push(effect);
    })
    .unwrap();
    let (client_io, server_io) = tokio::io::duplex(16 * 1024);
    let task =
        tokio::spawn(host.serve(LocalWorkerIo::in_process(server_io), std::future::pending()));
    tokio::time::timeout(Duration::from_secs(5), async {
        let mut client = connect(client_io).await;
        client.handshake(handshake()).await.unwrap();
        let mut executing = client.clone();
        let response =
            tokio::spawn(async move { executing.invoke(invocation("in-flight", b"wait")).await });
        fixture.entered.notified().await;
        let shutdown = client
            .shutdown(wire::ShutdownRequest {
                request_id: "stop-1".into(),
                reason: "test".into(),
                force: Some(true),
                deadline_unix_ms: None,
            })
            .await
            .unwrap()
            .into_inner();
        assert_eq!(shutdown.status, "stopped");
        assert_eq!(
            response
                .await
                .unwrap()
                .unwrap()
                .into_inner()
                .side_effect_state,
            "OutcomeUnknown"
        );
    })
    .await
    .unwrap();
    tokio::time::timeout(Duration::from_secs(5), task)
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    let records = interruptions.lock().unwrap();
    assert_eq!(records.len(), 1);
    assert_eq!(records[0].request_id, "in-flight");
    assert_eq!(
        records[0].reason,
        crate::worker_host::InterruptionReason::ForcedShutdown
    );
}

#[tokio::test]
async fn invocation_deadline_returns_nonretryable_unknown_outcome_and_a_report() {
    let interruptions = Arc::new(Mutex::new(Vec::new()));
    let observed = interruptions.clone();
    let host = LocalWorkerHost::new(
        expected(),
        Arc::new(ReadOnlyFixture::default()),
        move |effect| {
            observed.lock().unwrap().push(effect);
        },
    )
    .unwrap();
    let (client_io, server_io) = tokio::io::duplex(16 * 1024);
    let task =
        tokio::spawn(host.serve(LocalWorkerIo::in_process(server_io), std::future::pending()));
    tokio::time::timeout(Duration::from_secs(5), async {
        let mut client = connect(client_io).await;
        client.handshake(handshake()).await.unwrap();
        let mut request = invocation("timed-out", b"wait");
        request.deadline_unix_ms = unix_ms() + 200;
        let response = client.invoke(request).await.unwrap().into_inner();
        assert_eq!(response.status, "timed_out");
        assert_eq!(response.side_effect_state, "OutcomeUnknown");
        let error = response
            .error
            .expect("interrupted invocation must report reconciliation");
        assert_eq!(error.code, "side_effect_unknown");
        assert!(!error.retryable);
        client
            .shutdown(wire::ShutdownRequest {
                request_id: "stop".into(),
                reason: "test".into(),
                ..Default::default()
            })
            .await
            .unwrap();
        task.await.unwrap().unwrap();
    })
    .await
    .unwrap();
    let records = interruptions.lock().unwrap();
    assert_eq!(records.len(), 1);
    assert_eq!(
        records[0].reason,
        crate::worker_host::InterruptionReason::InvocationDeadline
    );
}

#[tokio::test]
async fn disconnect_revokes_the_session_and_reports_outstanding_calls() {
    let fixture = Arc::new(ReadOnlyFixture::default());
    let interruptions = Arc::new(Mutex::new(Vec::new()));
    let observed = interruptions.clone();
    let host = LocalWorkerHost::new(expected(), fixture.clone(), move |effect| {
        observed.lock().unwrap().push(effect);
    })
    .unwrap();
    let (client_io, server_io) = tokio::io::duplex(16 * 1024);
    let task =
        tokio::spawn(host.serve(LocalWorkerIo::in_process(server_io), std::future::pending()));
    tokio::time::timeout(Duration::from_secs(2), async {
        let mut client = connect(client_io).await;
        client.handshake(handshake()).await.unwrap();
        let executing =
            tokio::spawn(async move { client.invoke(invocation("outstanding", b"wait")).await });
        fixture.entered.notified().await;
        executing.abort();
        assert!(executing.await.unwrap_err().is_cancelled());
        task.await.unwrap().unwrap();
    })
    .await
    .unwrap();
    let records = interruptions.lock().unwrap();
    assert_eq!(records.len(), 1);
    assert_eq!(
        records[0].reason,
        crate::worker_host::InterruptionReason::WorkerFailed
    );
    assert_eq!(records[0].request_id, "outstanding");
}

#[tokio::test]
async fn aborting_server_scope_reports_and_closes_outstanding_invocations() {
    let fixture = Arc::new(ReadOnlyFixture::default());
    let interruptions = Arc::new(Mutex::new(Vec::new()));
    let observed = interruptions.clone();
    let host = LocalWorkerHost::new(expected(), fixture.clone(), move |effect| {
        observed.lock().unwrap().push(effect);
    })
    .unwrap();
    let (client_io, server_io) = tokio::io::duplex(16 * 1024);
    let task =
        tokio::spawn(host.serve(LocalWorkerIo::in_process(server_io), std::future::pending()));
    let mut client = connect(client_io).await;
    client.handshake(handshake()).await.unwrap();
    let mut executing = client.clone();
    let request =
        tokio::spawn(async move { executing.invoke(invocation("scope-end", b"wait")).await });
    fixture.entered.notified().await;
    task.abort();
    assert!(task.await.unwrap_err().is_cancelled());
    {
        let report = interruptions.lock().unwrap();
        assert_eq!(report.len(), 1);
        assert_eq!(
            report[0].reason,
            crate::worker_host::InterruptionReason::WorkerFailed
        );
    }
    let _ = tokio::time::timeout(Duration::from_millis(500), request)
        .await
        .expect("connection outlived the Worker scope")
        .unwrap();
}

#[cfg(windows)]
#[tokio::test]
async fn windows_named_pipe_runs_the_same_authenticated_service() {
    use tokio::net::windows::named_pipe::ClientOptions;

    let unique = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let pipe_id = format!("worker-test-{}-{unique}", std::process::id());
    let address = format!(r"\\.\pipe\codeagent-{pipe_id}");
    let host =
        LocalWorkerHost::new(expected(), Arc::new(ReadOnlyFixture::default()), |_| {}).unwrap();
    let task = tokio::spawn(async move {
        let io = crate::worker_host::rpc::accept_named_pipe(&pipe_id)
            .await
            .unwrap();
        host.serve(io, std::future::pending()).await.unwrap();
    });
    tokio::time::timeout(Duration::from_secs(5), async {
        let channel = Endpoint::from_static("http://codeagent.local")
            .connect_with_connector(service_fn(move |_| {
                let address = address.clone();
                async move {
                    // 服务端任务可能还未创建管道。仅重试本机句柄不存在的启动竞争。
                    loop {
                        match ClientOptions::new().open(&address) {
                            Ok(pipe) => return Ok(TokioIo::new(pipe)),
                            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                                tokio::time::sleep(Duration::from_millis(5)).await
                            }
                            Err(error) => return Err(error),
                        }
                    }
                }
            }))
            .await
            .unwrap();
        let mut client = WorkerClient::new(channel);
        assert!(
            client
                .handshake(handshake())
                .await
                .unwrap()
                .into_inner()
                .accepted
        );
        let response = client
            .shutdown(wire::ShutdownRequest {
                request_id: "stop".into(),
                reason: "test".into(),
                ..Default::default()
            })
            .await
            .unwrap()
            .into_inner();
        assert_eq!(response.status, "stopped");
        task.await.unwrap();
    })
    .await
    .unwrap();
}
