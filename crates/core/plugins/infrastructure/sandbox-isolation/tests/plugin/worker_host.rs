use codeagent_plugin_configuration_and_feature_flags::ConfigManager;
use codeagent_plugin_sandbox_isolation::worker_host::{
    ResourceLimits, WorkerHostPlugin, WorkerHostService,
    rpc::{LocalWorkerIo, ReadOnlyWorker, WorkerReadError, WorkerReadiness, WorkerRpcConfig},
};
use cordis_plugin_sdk::sdk::PropertyContextExt as _;
use cordis_plugin_sdk::{PreparedPlugin, Runtime};
use tokio::io::AsyncReadExt;

struct Echo;

#[tonic::async_trait]
impl ReadOnlyWorker for Echo {
    async fn invoke(&self, _: &str, input: Vec<u8>) -> Result<Vec<u8>, WorkerReadError> {
        Ok(input)
    }
}

#[tokio::test]
async fn worker_host_publishes_a_live_candidate_factory() {
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let ctx = runtime.context();
    let handle = ctx
        .spawn(PreparedPlugin::prepare(WorkerHostPlugin, ()).unwrap())
        .await
        .unwrap();
    // Retain a value snapshot to test the backend after Cordis withdrawal.
    let service = ctx
        .get::<WorkerHostService>()
        .unwrap()
        .call(|service, _| service.clone())
        .unwrap();
    let config = config();
    let snapshot = ConfigManager::new().current();

    let candidate = service
        .open_candidate(config.clone(), Echo, |_| {}, &snapshot, None, async {
            Ok(())
        })
        .unwrap();
    assert_eq!(
        *candidate.readiness().borrow(),
        WorkerReadiness::WaitingForHandshake
    );

    let (mut peer, host_io) = tokio::io::duplex(512);
    let connection =
        tokio::spawn(candidate.serve(LocalWorkerIo::in_process(host_io), std::future::pending()));
    tokio::time::timeout(std::time::Duration::from_secs(2), async {
        while service.active_connections() != 1 {
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();

    handle.dispose().await.unwrap();
    assert_eq!(service.active_connections(), 0);
    tokio::time::timeout(
        std::time::Duration::from_secs(2),
        peer.read_to_end(&mut Vec::new()),
    )
    .await
    .unwrap()
    .unwrap();
    connection.await.unwrap().unwrap();
    assert!(ctx.get::<WorkerHostService>().is_err());
    let error = service
        .open_candidate(config, Echo, |_| {}, &snapshot, None, async { Ok(()) })
        .err()
        .expect("retired host rejects candidates");
    assert_eq!(error.code(), tonic::Code::Unavailable);
}

fn config() -> WorkerRpcConfig {
    WorkerRpcConfig {
        launch_nonce: vec![1],
        plugin_id: "example".into(),
        plugin_version: "1.0.0".into(),
        host_api_range: ">=1.0.0 <2.0.0".into(),
        protocol_version: "codeagent.v1.worker".into(),
        capability_digest: "fixture".into(),
        capabilities: vec!["example.read".into()],
        limits: ResourceLimits {
            max_concurrency: 1,
            max_fuel: 10,
            max_deadline_ms: 5000,
        },
    }
}

#[tokio::test]
async fn retirement_cancels_outbound_handshake_and_closes_cached_connections() {
    use codeagent_plugin_sandbox_isolation::worker_host::rpc::LocalWorkerHost;
    use core_runtime_services::worker_host::{RemoteConnectMode, RemoteError};
    use std::{future::pending, time::Duration};
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let ctx = runtime.context();
    let handle = ctx
        .spawn(PreparedPlugin::prepare(WorkerHostPlugin, ()).unwrap())
        .await
        .unwrap();
    // Retain a value snapshot to test the backend after Cordis withdrawal.
    let service = ctx
        .get::<WorkerHostService>()
        .unwrap()
        .call(|service, _| service.clone())
        .unwrap();
    let (client, server) = tokio::io::duplex(32 * 1024);
    let host = LocalWorkerHost::new(config(), Echo, |_| {}).unwrap();
    let serving = tokio::spawn(host.serve(LocalWorkerIo::in_process(server), pending()));
    let remote = service
        .connect(
            LocalWorkerIo::in_process(client),
            config(),
            Duration::from_secs(10),
            RemoteConnectMode::ReadOnly,
        )
        .await
        .unwrap();
    assert!(service.active_connections() >= 1);
    let (silent_client, _silent_server) = tokio::io::duplex(512);
    let connecting_service = service.clone();
    let connecting = tokio::spawn(async move {
        connecting_service
            .connect(
                LocalWorkerIo::in_process(silent_client),
                config(),
                Duration::from_secs(10),
                RemoteConnectMode::ReadOnly,
            )
            .await
    });
    tokio::task::yield_now().await;
    tokio::time::timeout(Duration::from_secs(2), handle.dispose())
        .await
        .unwrap()
        .unwrap();
    assert!(matches!(
        connecting.await.unwrap(),
        Err(RemoteError::Unavailable)
    ));
    assert_eq!(service.active_connections(), 0);
    assert_eq!(remote.active_calls(), None);
    tokio::time::timeout(Duration::from_secs(2), remote.wait_until_unavailable())
        .await
        .unwrap();
    assert_eq!(
        remote.manual_health_probe(Duration::from_secs(1)).await,
        Err(RemoteError::Unavailable)
    );
    tokio::time::timeout(Duration::from_secs(2), serving)
        .await
        .unwrap()
        .unwrap()
        .unwrap();
}

#[tokio::test]
async fn withdrawing_serve_does_not_report_drain_until_the_original_inbound_io_drops() {
    use std::{future::pending, time::Duration};
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let ctx = runtime.context();
    let fiber = ctx
        .spawn(PreparedPlugin::prepare(WorkerHostPlugin, ()).unwrap())
        .await
        .unwrap();
    let service = ctx
        .get::<WorkerHostService>()
        .unwrap()
        .call(|service, _| service.clone())
        .unwrap();
    let snapshot = ConfigManager::new().current();
    let host = service
        .open_candidate(config(), Echo, |_| {}, &snapshot, None, async { Ok(()) })
        .unwrap();
    let (mut peer, server_io) = tokio::io::duplex(512);
    let (observed, mut dropped) = LocalWorkerIo::in_process(server_io).observe_drop();
    let serving = tokio::spawn(host.serve(LocalWorkerIo::new(observed), pending()));
    tokio::time::timeout(Duration::from_secs(2), async {
        while service.active_connections() != 1 {
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    serving.abort();
    assert!(serving.await.unwrap_err().is_cancelled());
    tokio::time::timeout(Duration::from_secs(2), fiber.dispose())
        .await
        .unwrap()
        .unwrap();
    assert!(
        dropped.try_recv().is_ok(),
        "drain must retain the lease until the original I/O is dropped"
    );
    tokio::time::timeout(Duration::from_secs(2), peer.read_to_end(&mut Vec::new()))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(service.active_connections(), 0);
}
