use agent_config::ConfigManager;
use agent_worker_host::{
    ResourceLimits, WorkerHostPlugin, WorkerHostService,
    rpc::{LocalWorkerIo, ReadOnlyWorker, WorkerReadError, WorkerReadiness, WorkerRpcConfig},
};
use cordis_kernel::{PreparedPlugin, Runtime};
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
    let service = ctx.try_service::<WorkerHostService>().unwrap();
    let config = WorkerRpcConfig {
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
    };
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
    assert!(ctx.try_service::<WorkerHostService>().is_err());
    let error = service
        .open_candidate(config, Echo, |_| {}, &snapshot, None, async { Ok(()) })
        .err()
        .expect("retired host rejects candidates");
    assert_eq!(error.code(), tonic::Code::Unavailable);
}
