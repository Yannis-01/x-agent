//! 回归同时升级的提供方和消费方，验证失联后按同一依赖计划回滚。

use super::*;
use codeagent_plugin_extension_management::PluginManifestExt as _;
use codeagent_plugin_extension_management::ServiceRequirement;
use tokio::task::JoinHandle;

struct ConnectedWorker {
    candidate: WorkerCandidate,
    client: WorkerClient<Channel>,
    server: JoinHandle<Result<(), tonic::transport::Error>>,
}

impl ConnectedWorker {
    async fn close(self) -> WorkerCandidate {
        drop(self.client);
        timeout(TIMEOUT, self.server)
            .await
            .unwrap()
            .unwrap()
            .unwrap();
        self.candidate
    }
}

async fn publish_group(router: &mut PluginRouter, version: &str) -> [ConnectedWorker; 2] {
    let provider = fixture_manifest(PLUGIN, version);
    let mut consumer = fixture_manifest(OTHER, version);
    consumer.required_services.push(ServiceRequirement {
        name: format!("{PLUGIN}.read"),
        version_range: "^1".into(),
    });
    let mut configs = Vec::new();
    for manifest in [provider, consumer] {
        let mut config = worker_config(&manifest.plugin_id, version);
        config.capability_digest = manifest.worker_capability_digest().unwrap();
        configs.push(config);
        router
            .register(VerifiedPlugin {
                artifact_sha256: manifest.artifact_sha256.clone(),
                manifest,
            })
            .unwrap();
    }
    let request = LoadRequest::new([
        PluginIdentity::new(PLUGIN, version),
        PluginIdentity::new(OTHER, version),
    ]);
    let plan = router.resolve_dependencies(&request).unwrap();
    let mut workers = Vec::new();
    for config in configs {
        let handshake = worker_config(&config.plugin_id, version);
        let handshake = WorkerRpcConfig {
            capability_digest: config.capability_digest.clone(),
            ..handshake
        };
        let mut host = host_from_config(config, async { Ok(()) });
        let candidate = WorkerCandidate::start_from_plan(router, &plan, &mut host).unwrap();
        let (peer, io) = duplex(16 * 1024);
        let server = tokio::spawn(host.serve(LocalWorkerIo::in_process(io), pending()));
        let mut client = connect(peer).await;
        handshake_config(&mut client, handshake).await;
        assert_eq!(
            timeout(TIMEOUT, candidate.wait_for_startup())
                .await
                .unwrap(),
            WorkerReadiness::Ready
        );
        candidate.report_readiness(router).unwrap();
        workers.push(ConnectedWorker {
            candidate,
            client,
            server,
        });
    }
    let [provider, consumer] = workers.try_into().ok().unwrap();
    WorkerCandidate::promote_plan(router, &plan, &[&provider.candidate, &consumer.candidate])
        .unwrap();
    [provider, consumer]
}

#[tokio::test]
async fn worker_group_disconnect_can_restore_both_live_predecessors() {
    let mut router = PluginRouter::default();
    let [old_provider, old_consumer] = publish_group(&mut router, OLD).await;
    let [new_provider, new_consumer] = publish_group(&mut router, NEW).await;
    let in_flight = router.pin_turn("in-flight", &[OTHER]).unwrap();
    let failed = new_provider.close().await;
    let routes = [
        (&failed, &old_provider.candidate),
        (&new_consumer.candidate, &old_consumer.candidate),
    ];

    assert_eq!(
        failed
            .recover_disconnected_group(&mut router, &routes)
            .unwrap(),
        WorkerRecovery::RolledBack(PluginIdentity::new(PLUGIN, OLD))
    );
    let new_pins = router.pin_turn("new-turn", &[OTHER]).unwrap();
    for id in [PLUGIN, OTHER] {
        assert_eq!(new_pins[id], OLD);
        assert_eq!(router.turn_pins("in-flight"), Some(&in_flight));
    }
    let _ = old_provider.close().await;
    let _ = old_consumer.close().await;
    let _ = new_consumer.close().await;
}

#[tokio::test]
async fn worker_group_with_a_dead_predecessor_is_withdrawn_as_a_unit() {
    let mut router = PluginRouter::default();
    let [old_provider, old_consumer] = publish_group(&mut router, OLD).await;
    let [new_provider, new_consumer] = publish_group(&mut router, NEW).await;
    let in_flight = router.pin_turn("before-loss", &[OTHER]).unwrap();
    let failed = new_provider.close().await;
    let dead_standby = old_consumer.close().await;
    let routes = [
        (&failed, &old_provider.candidate),
        (&new_consumer.candidate, &dead_standby),
    ];
    assert_eq!(
        failed
            .recover_disconnected_group(&mut router, &routes)
            .unwrap(),
        WorkerRecovery::Withdrawn
    );
    for id in [PLUGIN, OTHER] {
        assert_eq!(router.routed_version(id), Err(RouteError::NoRoutedVersion));
    }
    assert_eq!(router.turn_pins("before-loss"), Some(&in_flight));
    let _ = old_provider.close().await;
    let _ = new_consumer.close().await;
}

#[tokio::test]
async fn providing_only_the_worker_that_disconnected_cannot_partially_roll_back_the_group() {
    let mut router = PluginRouter::default();
    let [old_provider, old_consumer] = publish_group(&mut router, OLD).await;
    let [new_provider, new_consumer] = publish_group(&mut router, NEW).await;
    let in_flight = router.pin_turn("in-flight", &[OTHER]).unwrap();
    let failed = new_provider.close().await;

    // 上一提供方仍存活，现行消费方却已固定到新版提供方。
    assert_eq!(
        router.rollback(PLUGIN, NEW),
        Err(RouteError::Dependencies(
            codeagent_plugin_extension_management::DependencyError::RebindRequired(
                PluginIdentity::new(OTHER, NEW),
            )
        ))
    );
    assert_eq!(router.routed_version(PLUGIN), Ok(NEW));
    assert_eq!(router.routed_version(OTHER), Ok(NEW));
    assert_eq!(
        failed
            .recover_disconnected(&mut router, Some(&old_provider.candidate))
            .unwrap(),
        WorkerRecovery::Withdrawn
    );
    for id in [PLUGIN, OTHER] {
        assert_eq!(router.routed_version(id), Err(RouteError::NoRoutedVersion));
    }
    assert_eq!(router.turn_pins("in-flight"), Some(&in_flight));
    let _ = old_provider.close().await;
    let _ = old_consumer.close().await;
    let _ = new_consumer.close().await;
}
