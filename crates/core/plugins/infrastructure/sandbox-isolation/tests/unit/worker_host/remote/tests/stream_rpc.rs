//! 真实 gRPC 双工流验证、取消和撤销路由。

use super::*;
use cordis_plugin_sdk::sdk::PropertyContextExt as _;
use futures_util::{Stream, StreamExt, stream};
use std::{
    pin::Pin,
    sync::{
        Mutex,
        atomic::{AtomicUsize, Ordering},
    },
};
use tonic::{Response, transport::Server};
use wire::worker_server::{Worker, WorkerServer};

#[path = "stream_rpc/hot_health.rs"]
mod hot_health;
#[path = "migration_rpc.rs"]
mod migration_rpc;

#[derive(Default)]
struct Activity {
    streaming_calls: AtomicUsize,
    unary_calls: AtomicUsize,
    health_calls: AtomicUsize,
    stream_started: Notify,
    cancellations: Mutex<Vec<wire::CancelRequest>>,
    migrations: AtomicUsize,
    restores: AtomicUsize,
    migration_started: Notify,
}

struct Peer(Arc<Activity>);

#[tonic::async_trait]
impl Worker for Peer {
    type InvokeStreamStream = Pin<Box<dyn Stream<Item = Result<wire::InvokeChunk, Status>> + Send>>;

    async fn handshake(
        &self,
        request: Request<wire::HandshakeRequest>,
    ) -> Result<Response<wire::HandshakeResponse>, Status> {
        let config = config();
        let request = request.into_inner();
        if request.launch_nonce != config.launch_nonce || request.plugin_id != config.plugin_id {
            return Err(Status::unauthenticated("wrong scripted peer"));
        }
        Ok(Response::new(wire::HandshakeResponse {
            accepted: true,
            capabilities: config.capabilities,
            protocol_version: request.protocol_version,
            launch_nonce: request.launch_nonce,
            request_id: request.request_id,
            ..Default::default()
        }))
    }

    async fn health(
        &self,
        request: Request<wire::HealthRequest>,
    ) -> Result<Response<wire::HealthReport>, Status> {
        self.0.health_calls.fetch_add(1, Ordering::AcqRel);
        let config = config();
        Ok(Response::new(wire::HealthReport {
            status: "healthy".into(),
            protocol_version: config.protocol_version,
            capabilities: config.capabilities,
            request_id: Some(request.into_inner().request_id),
            ..Default::default()
        }))
    }

    async fn invoke_stream(
        &self,
        request: Request<wire::InvokeRequest>,
    ) -> Result<Response<Self::InvokeStreamStream>, Status> {
        self.0.streaming_calls.fetch_add(1, Ordering::AcqRel);
        let request = request.into_inner();
        if request.input == b"remote-decline" {
            return Err(Status::permission_denied("scripted admission decline"));
        }
        if request.input == b"slow" {
            tokio::time::sleep(Duration::from_millis(250)).await;
        }
        let mut output = wire::InvokeChunk {
            request_id: request.request_id.clone(),
            stream_sequence: 1,
            chunk: request.input.to_ascii_uppercase(),
            ..Default::default()
        };
        if request.input == b"hold" {
            let activity = self.0.clone();
            let wait = stream::once(async move {
                activity.stream_started.notify_one();
                pending().await
            });
            return Ok(Response::new(Box::pin(
                stream::iter([Ok(output)]).chain(wait),
            )));
        }
        if request.input == b"malformed" {
            output.request_id = "wrong-request".into();
        }
        let terminal = wire::InvokeChunk {
            request_id: request.request_id,
            stream_sequence: 2,
            terminal_status: match request.input.as_slice() {
                b"fault" => "failed",
                b"worker-cancelled" => "cancelled",
                _ => "completed",
            }
            .into(),
            ..Default::default()
        };
        Ok(Response::new(Box::pin(stream::iter([
            Ok(output),
            Ok(terminal),
        ]))))
    }

    async fn invoke(
        &self,
        _request: Request<wire::InvokeRequest>,
    ) -> Result<Response<wire::InvokeResponse>, Status> {
        self.0.unary_calls.fetch_add(1, Ordering::AcqRel);
        Err(Status::unimplemented("scripted stream only"))
    }

    async fn cancel(
        &self,
        request: Request<wire::CancelRequest>,
    ) -> Result<Response<wire::CancelResponse>, Status> {
        let request = request.into_inner();
        let request_id = request.request_id.clone();
        self.0.cancellations.lock().unwrap().push(request);
        Ok(Response::new(wire::CancelResponse {
            request_id,
            status: "cancelled".into(),
            side_effect_state: "None".into(),
            error: None,
        }))
    }

    async fn capabilities(
        &self,
        _request: Request<wire::CapabilitiesRequest>,
    ) -> Result<Response<wire::CapabilitiesResponse>, Status> {
        Err(Status::unimplemented("scripted stream only"))
    }

    async fn migrate_state(
        &self,
        request: Request<wire::StateMigrationRequest>,
    ) -> Result<Response<wire::StateMigrationResponse>, Status> {
        migration_rpc::reply(&self.0, request.into_inner())
            .await
            .map(Response::new)
    }

    async fn restore_state(
        &self,
        request: Request<wire::StateRestoreRequest>,
    ) -> Result<Response<wire::StateRestoreResponse>, Status> {
        Ok(Response::new(migration_rpc::restore_reply(
            &self.0,
            request.into_inner(),
        )))
    }

    async fn invoke_stateful_text(
        &self,
        request: Request<wire::StatefulTextRequest>,
    ) -> Result<Response<wire::StatefulTextResponse>, Status> {
        Ok(Response::new(migration_rpc::stateful_text_reply(
            request.into_inner(),
        )))
    }

    async fn shutdown(
        &self,
        _request: Request<wire::ShutdownRequest>,
    ) -> Result<Response<wire::ShutdownResponse>, Status> {
        Err(Status::unimplemented("scripted stream only"))
    }
}

#[tokio::test]
async fn outbound_worker_failure_cools_down_then_uses_only_health_rpc_to_recover() {
    let activity = Arc::new(Activity::default());
    let (caller, callee) = tokio::io::duplex(32 * 1024);
    let service = WorkerServer::new(Peer(activity.clone()));
    let served = tokio::spawn(async move {
        Server::builder()
            .add_service(service)
            .serve_with_incoming(
                stream::iter([Ok::<_, io::Error>(callee)]).chain(stream::pending()),
            )
            .await
            .unwrap();
    });
    let remote = ReadOnlyRemote::connect_monitored(
        LocalWorkerIo::in_process(caller),
        &config(),
        Duration::from_secs(2),
        RemoteHealthConfig {
            policy: codeagent_plugin_extension_management::RuntimeHealthPolicy {
                cooldown: Duration::from_millis(250),
                latency_baseline: codeagent_plugin_extension_management::LatencyBaseline::Fixed(
                    Duration::from_millis(100),
                ),
                ..Default::default()
            },
            probe_timeout: Duration::from_secs(1),
        },
        false,
    )
    .await
    .unwrap();
    let health = tokio::spawn({
        let remote = remote.clone();
        async move { remote.supervise_health().await }
    });
    let limit = || Instant::now() + Duration::from_secs(2);

    // 未通过本机验证、未派发或被调用方主动取消的请求不应污染错误率。
    let mut denied = request("denied", b"text");
    denied.capability = "other".into();
    assert_eq!(
        remote.invoke_stream(denied, limit(), pending()).await,
        Err(RemoteError::PermissionDenied)
    );
    assert_eq!(
        remote
            .invoke_stream(
                request("remote-decline", b"remote-decline"),
                limit(),
                pending()
            )
            .await,
        Err(RemoteError::PermissionDenied)
    );
    assert_eq!(
        remote
            .invoke_stream(request("expired", b"text"), Instant::now(), pending())
            .await,
        Err(RemoteError::Timeout)
    );
    assert_eq!(
        remote
            .invoke_stream(request("cancel-before-send", b"text"), limit(), async {})
            .await,
        Err(RemoteError::Cancelled)
    );
    assert_eq!(
        remote
            .invoke_stream(
                request("cancel-after-send", b"hold"),
                limit(),
                activity.stream_started.notified()
            )
            .await,
        Err(RemoteError::Cancelled)
    );
    assert_eq!(remote.health_report().unwrap().samples, 0);
    assert_eq!(
        remote
            .invoke_stream(request("failure", b"fault"), limit(), pending())
            .await,
        Err(RemoteError::Unavailable)
    );
    assert_eq!(remote.health_report().unwrap().error_rate, 1.0);
    assert_eq!(
        remote
            .invoke_stream(request("fenced", b"text"), limit(), pending())
            .await,
        Err(RemoteError::Unavailable)
    );
    assert_eq!(activity.streaming_calls.load(Ordering::Acquire), 3);
    assert_eq!(activity.health_calls.load(Ordering::Acquire), 1);

    timeout(Duration::from_secs(2), async {
        while remote.health_report().unwrap().state
            != codeagent_plugin_extension_management::RuntimeHealthState::Healthy
        {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .unwrap();
    assert_eq!(activity.streaming_calls.load(Ordering::Acquire), 3);
    assert_eq!(activity.health_calls.load(Ordering::Acquire), 4);
    assert_eq!(remote.health_report().unwrap().samples, 1);
    assert_eq!(
        remote
            .invoke_stream(request("after-probe", b"text"), limit(), pending())
            .await,
        Ok("TEXT".into())
    );
    assert_eq!(
        remote
            .invoke_stream(request("latency", b"slow"), limit(), pending())
            .await,
        Ok("SLOW".into())
    );
    let report = remote.health_report().unwrap();
    assert!(report.p95_latency_ms > 200.0);
    assert_eq!(
        report.state,
        codeagent_plugin_extension_management::RuntimeHealthState::Unhealthy
    );
    timeout(Duration::from_secs(2), async {
        while remote.health_report().unwrap().state
            != codeagent_plugin_extension_management::RuntimeHealthState::Healthy
        {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .unwrap();
    // 没有宿主取消信号时，Worker 主动报告取消仍然是业务调用失败。
    assert_eq!(
        remote
            .invoke_stream(
                request("worker-cancelled", b"worker-cancelled"),
                limit(),
                pending()
            )
            .await,
        Err(RemoteError::Cancelled)
    );
    assert_eq!(
        remote.health_report().unwrap().state,
        codeagent_plugin_extension_management::RuntimeHealthState::Unhealthy
    );
    health.abort();
    served.abort();
}

#[tokio::test]
async fn outbound_streams_cancel_the_same_invocation_and_never_replay_bad_frames() {
    let activity = Arc::new(Activity::default());
    let (caller, callee) = tokio::io::duplex(32 * 1024);
    let worker = WorkerServer::new(Peer(activity.clone()));
    let (stop, stopped) = tokio::sync::oneshot::channel();
    let served = tokio::spawn(async move {
        Server::builder()
            .add_service(worker)
            .serve_with_incoming_shutdown(
                stream::iter([Ok::<_, io::Error>(callee)]).chain(stream::pending()),
                async {
                    let _ = stopped.await;
                },
            )
            .await
            .unwrap();
    });
    let remote = ReadOnlyRemote::connect(
        LocalWorkerIo::in_process(caller),
        &config(),
        Duration::from_secs(2),
    )
    .await
    .unwrap();
    let deadline = || Instant::now() + Duration::from_secs(2);
    assert_eq!(
        remote
            .invoke_stream(request("good", b"text"), deadline(), pending())
            .await,
        Ok("TEXT".into())
    );
    assert_eq!(
        remote
            .invoke_stream(
                request("active", b"hold"),
                deadline(),
                activity.stream_started.notified()
            )
            .await,
        Err(RemoteError::Cancelled)
    );
    assert_eq!(
        remote
            .invoke_stream(request("another", b"done"), deadline(), pending())
            .await,
        Ok("DONE".into())
    );
    assert_eq!(
        remote
            .invoke_stream(request("bad", b"malformed"), deadline(), pending())
            .await,
        Err(RemoteError::InvalidReply)
    );
    timeout(Duration::from_secs(1), remote.wait_until_unavailable())
        .await
        .unwrap();
    assert_eq!(
        remote
            .invoke_stream(request("fenced", b"text"), deadline(), pending())
            .await,
        Err(RemoteError::Unavailable)
    );
    assert_eq!(activity.streaming_calls.load(Ordering::Acquire), 4);
    assert_eq!(activity.unary_calls.load(Ordering::Acquire), 0);
    {
        let cancellations = activity.cancellations.lock().unwrap();
        assert_eq!(cancellations.len(), 2);
        assert_eq!(cancellations[0].request_id, "cancel:active");
        assert_eq!(cancellations[0].cancellation_token, "token-active");
        assert_eq!(cancellations[1].request_id, "cancel:bad");
    }
    drop(remote);
    stop.send(()).unwrap();
    timeout(Duration::from_secs(2), served)
        .await
        .unwrap()
        .unwrap();
}

#[tokio::test]
async fn manual_worker_health_never_consumes_or_repairs_the_business_breaker() {
    let activity = Arc::new(Activity::default());
    let (caller, callee) = tokio::io::duplex(32 * 1024);
    let server = WorkerServer::new(Peer(activity.clone()));
    let served = tokio::spawn(async move {
        Server::builder()
            .add_service(server)
            .serve_with_incoming(
                stream::iter([Ok::<_, io::Error>(callee)]).chain(stream::pending()),
            )
            .await
            .unwrap();
    });
    let remote = ReadOnlyRemote::connect_monitored(
        LocalWorkerIo::in_process(caller),
        &config(),
        Duration::from_secs(1),
        RemoteHealthConfig {
            policy: codeagent_plugin_extension_management::RuntimeHealthPolicy::default(),
            probe_timeout: Duration::from_millis(100),
        },
        false,
    )
    .await
    .unwrap();
    assert_eq!(remote.last_fault(), None);
    let future = remote.invoke_stream(
        request("fault", b"fault"),
        Instant::now() + Duration::from_secs(1),
        pending(),
    );
    assert_eq!(future.await, Err(RemoteError::Unavailable));
    let fault = remote.last_fault().unwrap();
    assert_eq!(
        fault.code,
        crate::worker_host::WorkerFaultCode::InvocationFailed
    );
    assert_eq!(fault.origin, crate::worker_host::WorkerFaultOrigin::Guest);
    let before = remote.health_report().unwrap();
    assert_eq!(
        before.state,
        codeagent_plugin_extension_management::RuntimeHealthState::Unhealthy
    );
    assert_eq!(
        remote.manual_health_probe(Duration::from_secs(1)).await,
        Ok(WorkerProbeState::Healthy)
    );
    assert_eq!(remote.last_fault(), Some(fault));
    let after = remote.health_report().unwrap();
    assert_eq!(after.samples, before.samples);
    assert_eq!(after.state, before.state);
    assert_eq!(after.breaker, before.breaker);
    assert_eq!(activity.health_calls.load(Ordering::Acquire), 2);
    assert_eq!(activity.streaming_calls.load(Ordering::Acquire), 1);
    served.abort();
}

#[tokio::test]
async fn host_retirement_sends_cancel_and_receives_ack_before_closing_outbound_io() {
    use crate::worker_host::WorkerHostPlugin;
    use cordis_plugin_sdk::{PreparedPlugin, Runtime};
    use core_runtime_services::worker_host::{RemoteConnectMode, WorkerHostService};
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let ctx = runtime.context();
    let fiber = ctx
        .spawn(PreparedPlugin::prepare(WorkerHostPlugin, ()).unwrap())
        .await
        .unwrap();
    let service = ctx
        .reflect()
        .get::<WorkerHostService>(cordis_plugin_sdk::ServiceVisibility::Published)
        .unwrap()
        .unwrap();
    let activity = Arc::new(Activity::default());
    let (caller, callee) = tokio::io::duplex(32 * 1024);
    let worker = WorkerServer::new(Peer(activity.clone()));
    let served = tokio::spawn(async move {
        Server::builder()
            .add_service(worker)
            .serve_with_incoming(
                stream::iter([Ok::<_, io::Error>(callee)]).chain(stream::pending()),
            )
            .await
            .unwrap();
    });
    let remote = service
        .connect(
            LocalWorkerIo::in_process(caller),
            config(),
            Duration::from_secs(2),
            RemoteConnectMode::ReadOnly,
        )
        .await
        .unwrap();
    let invoking = remote.clone();
    let invocation = tokio::spawn(async move {
        invoking
            .invoke_stream(
                request("retiring", b"hold"),
                Instant::now() + Duration::from_secs(2),
                pending(),
            )
            .await
    });
    timeout(Duration::from_secs(2), activity.stream_started.notified())
        .await
        .unwrap();
    timeout(Duration::from_secs(2), fiber.dispose())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(invocation.await.unwrap(), Err(RemoteError::Unavailable));
    let cancellations = activity.cancellations.lock().unwrap();
    assert_eq!(cancellations.len(), 1);
    assert_eq!(cancellations[0].cancellation_token, "token-retiring");
    assert!(
        remote.last_fault().is_none(),
        "the Cancel acknowledgement must arrive before transport closure"
    );
    assert_eq!(service.active_connections(), 0);
    served.abort();
}
