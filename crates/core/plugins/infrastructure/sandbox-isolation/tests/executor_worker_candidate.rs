//! 使用真实的进程内 Worker RPC 验证探测和切流之间的边界。

use codeagent_plugin_configuration_and_feature_flags::ConfigManager;
use codeagent_plugin_extension_management::PluginManifestExt as _;
use codeagent_plugin_extension_management::{
    LoadRequest, PluginIdentity, PluginManifest, PluginRouter, RouteError, VerifiedPlugin,
};
use codeagent_plugin_sandbox_isolation::executor::{
    WorkerCandidate, WorkerCandidateError, WorkerRecovery,
};
use codeagent_plugin_sandbox_isolation::worker_host::{
    ResourceLimits,
    rpc::{
        LocalWorkerHost, LocalWorkerIo, ReadOnlyWorker, WorkerReadError, WorkerReadiness,
        WorkerRpcConfig,
    },
};
use external_wire::worker::{HandshakeRequest, worker_client::WorkerClient};
use hyper_util::rt::TokioIo;
use std::{
    future::{Future, pending},
    time::Duration,
};
use tokio::{
    io::{DuplexStream, duplex},
    sync::oneshot,
    time::timeout,
};
use tonic::transport::{Channel, Endpoint};
use tower::service_fn;

const PLUGIN: &str = "fixture.worker";
const OTHER: &str = "other.worker";
const OLD: &str = "1.0.0";
const NEW: &str = "1.1.0";
const TIMEOUT: Duration = Duration::from_secs(3);

#[path = "executor_worker_candidate/group_recovery.rs"]
mod group_recovery;
#[path = "executor_worker_candidate/signed.rs"]
mod signed;

struct ReadOnlyFixture;

#[tonic::async_trait]
impl ReadOnlyWorker for ReadOnlyFixture {
    async fn invoke(&self, _: &str, input: Vec<u8>) -> Result<Vec<u8>, WorkerReadError> {
        Ok(input)
    }
}

fn rpc_config(version: &str) -> WorkerRpcConfig {
    worker_config(PLUGIN, version)
}

fn worker_config(plugin: &str, version: &str) -> WorkerRpcConfig {
    let manifest = fixture_manifest(plugin, version);
    WorkerRpcConfig {
        launch_nonce: vec![7; 32],
        plugin_id: plugin.into(),
        plugin_version: version.into(),
        host_api_range: "^1".into(),
        protocol_version: "codeagent.v1.worker".into(),
        capability_digest: manifest.worker_capability_digest().unwrap(),
        capabilities: manifest
            .capabilities
            .into_iter()
            .map(|capability| capability.name)
            .collect(),
        limits: ResourceLimits {
            max_concurrency: 1,
            max_fuel: 1,
            max_deadline_ms: 100,
        },
    }
}

fn host(
    version: &str,
    probe: impl Future<Output = Result<(), WorkerReadError>> + Send + 'static,
) -> LocalWorkerHost {
    host_for(PLUGIN, version, probe)
}

fn host_for(
    plugin: &str,
    version: &str,
    probe: impl Future<Output = Result<(), WorkerReadError>> + Send + 'static,
) -> LocalWorkerHost {
    host_from_config(worker_config(plugin, version), probe)
}

fn host_from_config(
    config: WorkerRpcConfig,
    probe: impl Future<Output = Result<(), WorkerReadError>> + Send + 'static,
) -> LocalWorkerHost {
    LocalWorkerHost::with_published_profile(
        config,
        ReadOnlyFixture,
        |_| {},
        &ConfigManager::new().current(),
        None,
        probe,
    )
    .unwrap()
}

#[test]
fn candidate_config_cannot_disagree_with_the_registered_manifest() {
    let mut router = router_with_current_route();
    let changes: [fn(&mut WorkerRpcConfig); 8] = [
        |config| config.host_api_range = "^2".into(),
        |config| config.protocol_version = "codeagent.v2.worker".into(),
        |config| config.capability_digest = "unknown-digest".into(),
        |config| config.capabilities = vec!["unauthorized.read".into()],
        |config| config.capabilities.push(config.capabilities[0].clone()),
        |config| config.limits.max_concurrency = 2,
        |config| config.limits.max_deadline_ms = 1001,
        |config| config.limits.max_fuel = 2,
    ];
    for change in changes {
        let mut config = rpc_config(NEW);
        change(&mut config);
        let mut host = host_from_config(config, async { Ok(()) });
        assert!(WorkerCandidate::start(&mut router, &mut host).is_err());
    }
    let mut valid = host(NEW, async { Ok(()) });
    let _attempt = WorkerCandidate::start(&mut router, &mut valid).unwrap();
}

#[test]
fn manifest_digest_cannot_grant_an_unsupported_external_permission() {
    let mut router = PluginRouter::default();
    let mut manifest = fixture_manifest(PLUGIN, NEW);
    let mut config = rpc_config(NEW);
    let original = config.capability_digest.clone();
    manifest
        .permissions
        .filesystem_read
        .push("workspace".into());
    config.capability_digest = manifest.worker_capability_digest().unwrap();
    assert_ne!(config.capability_digest, original);
    router
        .register(VerifiedPlugin {
            artifact_sha256: manifest.artifact_sha256.clone(),
            manifest,
        })
        .unwrap();

    let mut host = host_from_config(config, async { Ok(()) });
    assert!(matches!(
        WorkerCandidate::start(&mut router, &mut host),
        Err(WorkerCandidateError::UnsupportedPermissions)
    ));
    assert_eq!(
        router.routed_version(PLUGIN),
        Err(RouteError::NoRoutedVersion)
    );
}

fn register(router: &mut PluginRouter, version: &str) {
    register_worker(router, PLUGIN, version)
}

fn register_worker(router: &mut PluginRouter, plugin: &str, version: &str) {
    let manifest = fixture_manifest(plugin, version);
    router
        .register(VerifiedPlugin {
            artifact_sha256: manifest.artifact_sha256.clone(),
            manifest,
        })
        .unwrap();
}

fn fixture_manifest(plugin: &str, version: &str) -> PluginManifest {
    let digest = "0".repeat(64);
    let (platform_os, platform_arch) = (std::env::consts::OS, std::env::consts::ARCH);
    PluginManifest::from_yaml(&format!(r#"
manifest_version: 1
plugin_id: {plugin}
plugin_version: {version}
publisher_id: fixture
key_id: fixture
runtime_kind: worker
target_platforms: [{platform_os}-{platform_arch}]
host_api_range: '^1'
protocol_version: codeagent.v1.worker
capabilities: [{{capability_type: memory, name: {plugin}.read, service_version: 1}}]
config_schema: config.json
state_schema: state.json
replace_policy: allowlisted
state_migration: none
health_policy: {{window_seconds: 300, error_rate_percent: 5, p95_baseline_multiplier: 2, cooldown_seconds: 60}}
resources: {{memory_bytes: 1024, fuel: 1, concurrency: 1, deadline_seconds: 1}}
artifact_sha256: '{digest}'
"#)).unwrap()
}

fn router_with_current_route() -> PluginRouter {
    let mut router = PluginRouter::default();
    register(&mut router, OLD);
    router.start(PLUGIN, OLD).unwrap();
    router.confirm_ready(PLUGIN, OLD).unwrap();
    router.promote(PLUGIN, OLD).unwrap();
    register(&mut router, NEW);
    router
}

async fn connect(peer: DuplexStream) -> WorkerClient<Channel> {
    let mut io = Some(peer);
    let channel = Endpoint::from_static("http://worker.invalid")
        .connect_with_connector(service_fn(move |_| {
            std::future::ready(
                io.take()
                    .map(TokioIo::new)
                    .ok_or_else(|| std::io::Error::other("fixture already connected")),
            )
        }))
        .await
        .unwrap();
    WorkerClient::new(channel)
}

async fn handshake(client: &mut WorkerClient<Channel>) {
    handshake_worker(client, PLUGIN).await
}

async fn handshake_worker(client: &mut WorkerClient<Channel>, plugin: &str) {
    handshake_version(client, plugin, NEW).await;
}

async fn handshake_version(client: &mut WorkerClient<Channel>, plugin: &str, version: &str) {
    handshake_config(client, worker_config(plugin, version)).await;
}

async fn handshake_config(client: &mut WorkerClient<Channel>, config: WorkerRpcConfig) {
    client
        .handshake(HandshakeRequest {
            plugin_id: config.plugin_id,
            plugin_version: config.plugin_version,
            host_api_range: config.host_api_range,
            protocol_version: config.protocol_version,
            capability_digest: config.capability_digest,
            launch_nonce: config.launch_nonce,
            runtime_kind: "worker".into(),
            request_id: Some("handshake".into()),
        })
        .await
        .unwrap();
}

#[tokio::test]
async fn runtime_disconnect_restores_only_a_live_predecessor_and_keeps_pins() {
    let mut router = PluginRouter::default();
    register(&mut router, OLD);
    register(&mut router, NEW);
    let mut old_host = host(OLD, async { Ok(()) });
    let old = WorkerCandidate::start(&mut router, &mut old_host).unwrap();
    let mut new_host = host(NEW, async { Ok(()) });
    let new = WorkerCandidate::start(&mut router, &mut new_host).unwrap();
    let (old_peer, old_io) = duplex(16 * 1024);
    let old_server = tokio::spawn(old_host.serve(LocalWorkerIo::in_process(old_io), pending()));
    let (new_peer, new_io) = duplex(16 * 1024);
    let new_server = tokio::spawn(new_host.serve(LocalWorkerIo::in_process(new_io), pending()));
    let mut old_client = connect(old_peer).await;
    let mut new_client = connect(new_peer).await;
    handshake_version(&mut old_client, PLUGIN, OLD).await;
    handshake(&mut new_client).await;
    for candidate in [&old, &new] {
        assert_eq!(
            timeout(TIMEOUT, candidate.wait_for_startup())
                .await
                .unwrap(),
            WorkerReadiness::Ready
        );
        candidate.promote(&mut router).unwrap();
    }
    assert_eq!(
        router.pin_turn("active-on-new", &[PLUGIN]).unwrap()[PLUGIN],
        NEW
    );
    assert!(new.recover_disconnected(&mut router, Some(&old)).is_err());
    assert_eq!(router.routed_version(PLUGIN), Ok(NEW));

    drop(new_client);
    timeout(TIMEOUT, new_server)
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    assert!(
        matches!(new.recover_disconnected(&mut router, Some(&old)).unwrap(), WorkerRecovery::RolledBack(plugin) if plugin.version == OLD)
    );
    assert_eq!(
        router.pin_turn("after-rollback", &[PLUGIN]).unwrap()[PLUGIN],
        OLD
    );
    assert_eq!(router.turn_pins("active-on-new").unwrap()[PLUGIN], NEW);
    assert!(new.recover_disconnected(&mut router, Some(&old)).is_err());

    drop(old_client);
    timeout(TIMEOUT, old_server)
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    assert!(matches!(
        old.recover_disconnected(&mut router, Some(&new)).unwrap(),
        WorkerRecovery::Withdrawn
    ));
    assert_eq!(
        router.routed_version(PLUGIN),
        Err(RouteError::NoRoutedVersion)
    );
    assert_eq!(router.turn_pins("after-rollback").unwrap()[PLUGIN], OLD);
}

#[tokio::test]
async fn authenticated_startup_probe_allows_promotion_of_the_matching_worker() {
    let mut router = router_with_current_route();
    let (allow_probe, enabled) = oneshot::channel();
    let mut host = host(NEW, async { enabled.await.map_err(|_| WorkerReadError) });
    let candidate = WorkerCandidate::start(&mut router, &mut host).unwrap();
    assert!(matches!(
        candidate.promote(&mut router),
        Err(WorkerCandidateError::NotReady(
            WorkerReadiness::WaitingForHandshake
        ))
    ));

    let (peer, io) = duplex(16 * 1024);
    let server = tokio::spawn(host.serve(LocalWorkerIo::in_process(io), pending()));
    let mut client = connect(peer).await;
    handshake(&mut client).await;
    assert!(matches!(
        candidate.promote(&mut router),
        Err(WorkerCandidateError::NotReady(WorkerReadiness::Probing))
    ));
    assert_eq!(router.routed_version(PLUGIN), Ok(OLD));
    allow_probe.send(()).unwrap();
    assert_eq!(
        timeout(TIMEOUT, candidate.wait_for_startup())
            .await
            .unwrap(),
        WorkerReadiness::Ready
    );
    assert_eq!(
        candidate.report_readiness(&mut router).unwrap(),
        WorkerReadiness::Ready
    );
    candidate.promote(&mut router).unwrap();
    assert_eq!(router.routed_version(PLUGIN), Ok(NEW));
    drop(client);
    timeout(TIMEOUT, server).await.unwrap().unwrap().unwrap();
}

#[tokio::test]
async fn disconnect_after_readiness_blocks_promotion_even_before_the_next_report() {
    let mut router = router_with_current_route();
    let mut host = host(NEW, async { Ok(()) });
    let candidate = WorkerCandidate::start(&mut router, &mut host).unwrap();
    let (peer, io) = duplex(16 * 1024);
    let server = tokio::spawn(host.serve(LocalWorkerIo::in_process(io), pending()));
    let mut client = connect(peer).await;
    handshake(&mut client).await;
    assert_eq!(
        timeout(TIMEOUT, candidate.wait_for_startup())
            .await
            .unwrap(),
        WorkerReadiness::Ready
    );
    candidate.report_readiness(&mut router).unwrap();
    drop(client);
    timeout(TIMEOUT, server).await.unwrap().unwrap().unwrap();

    assert!(matches!(
        candidate.promote(&mut router),
        Err(WorkerCandidateError::NotReady(WorkerReadiness::Closed))
    ));
    assert_eq!(router.promote(PLUGIN, NEW), Err(RouteError::InvalidState));
    assert_eq!(router.routed_version(PLUGIN), Ok(OLD));
}

#[test]
fn a_host_without_startup_probe_cannot_claim_a_candidate() {
    let mut router = router_with_current_route();
    let mut unprobed = LocalWorkerHost::new(rpc_config(NEW), ReadOnlyFixture, |_| {}).unwrap();
    assert!(matches!(
        WorkerCandidate::start(&mut router, &mut unprobed),
        Err(WorkerCandidateError::StartupObserverUnavailable)
    ));
    let mut configured = host(NEW, async { Ok(()) });
    let _first = WorkerCandidate::start(&mut router, &mut configured).unwrap();
    assert!(matches!(
        WorkerCandidate::start(&mut router, &mut configured),
        Err(WorkerCandidateError::StartupObserverUnavailable)
    ));
}

#[tokio::test]
async fn a_plan_cannot_switch_any_route_while_one_worker_remains_unready() {
    let mut router = router_with_current_route();
    register_worker(&mut router, OTHER, NEW);
    let requested = LoadRequest::new([
        PluginIdentity::new(PLUGIN, NEW),
        PluginIdentity::new(OTHER, NEW),
    ]);
    let plan = router.resolve_dependencies(&requested).unwrap();
    let (enable_probe, enabled) = oneshot::channel();
    let mut first = host(NEW, async { Ok(()) });
    let mut second = host_for(OTHER, NEW, async {
        enabled.await.map_err(|_| WorkerReadError)
    });
    let first_candidate = WorkerCandidate::start_from_plan(&mut router, &plan, &mut first).unwrap();
    let second_candidate =
        WorkerCandidate::start_from_plan(&mut router, &plan, &mut second).unwrap();
    let (first_peer, first_io) = duplex(16 * 1024);
    let first_server = tokio::spawn(first.serve(LocalWorkerIo::in_process(first_io), pending()));
    let (second_peer, second_io) = duplex(16 * 1024);
    let second_server = tokio::spawn(second.serve(LocalWorkerIo::in_process(second_io), pending()));
    let mut first_client = connect(first_peer).await;
    let mut second_client = connect(second_peer).await;
    handshake(&mut first_client).await;
    handshake_worker(&mut second_client, OTHER).await;
    assert_eq!(
        timeout(TIMEOUT, first_candidate.wait_for_startup())
            .await
            .unwrap(),
        WorkerReadiness::Ready
    );

    assert!(matches!(
        WorkerCandidate::promote_plan(&mut router, &plan, &[&first_candidate]),
        Err(WorkerCandidateError::PlanMismatch)
    ));
    assert!(matches!(
        WorkerCandidate::promote_plan(&mut router, &plan, &[&first_candidate, &second_candidate]),
        Err(WorkerCandidateError::NotReady(WorkerReadiness::Probing))
    ));
    assert_eq!(router.routed_version(PLUGIN), Ok(OLD));
    assert_eq!(
        router.routed_version(OTHER),
        Err(RouteError::NoRoutedVersion)
    );
    enable_probe.send(()).unwrap();
    assert_eq!(
        timeout(TIMEOUT, second_candidate.wait_for_startup())
            .await
            .unwrap(),
        WorkerReadiness::Ready
    );
    WorkerCandidate::promote_plan(&mut router, &plan, &[&first_candidate, &second_candidate])
        .unwrap();
    assert_eq!(router.routed_version(PLUGIN), Ok(NEW));
    assert_eq!(router.routed_version(OTHER), Ok(NEW));

    drop(first_client);
    drop(second_client);
    timeout(TIMEOUT, first_server)
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    timeout(TIMEOUT, second_server)
        .await
        .unwrap()
        .unwrap()
        .unwrap();
}

#[tokio::test]
async fn public_candidate_source_without_an_observer_is_rejected_without_panicking() {
    use core_runtime_services::worker_host::{WorkerCandidateProfile, WorkerCandidateSource};
    struct NoObserver(LocalWorkerHost);
    impl WorkerCandidateSource for NoObserver {
        fn readiness(&self) -> tokio::sync::watch::Receiver<WorkerReadiness> {
            self.0.readiness()
        }
        fn candidate_profile(&self) -> Option<WorkerCandidateProfile<'_>> {
            self.0.candidate_profile()
        }
        fn take_candidate_observer(
            &mut self,
        ) -> Option<tokio::sync::watch::Receiver<WorkerReadiness>> {
            None
        }
    }
    let mut router = router_with_current_route();
    let mut source = NoObserver(host(NEW, async { Ok(()) }));
    assert!(matches!(
        WorkerCandidate::start(&mut router, &mut source),
        Err(WorkerCandidateError::StartupObserverUnavailable)
    ));
    let mut valid = host(NEW, async { Ok(()) });
    assert!(WorkerCandidate::start(&mut router, &mut valid).is_ok());
}
