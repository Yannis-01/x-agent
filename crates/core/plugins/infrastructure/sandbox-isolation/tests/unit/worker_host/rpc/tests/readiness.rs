//! 用本机 RPC 验证候选 Worker 在探测通过前无法接纳调用。

use super::health::HealthFixture;
use super::*;
use codeagent_plugin_configuration_and_feature_flags::{
    ConfigManager, PublishedProfile, UpdatePolicy,
};

#[tokio::test]
async fn native_process_requires_a_health_roundtrip_after_authenticated_handshake() {
    let config = ConfigManager::new();
    let host = LocalWorkerHost::with_published_profile(
        expected(),
        HealthFixture,
        |_| {},
        &config.current(),
        None,
        async { Ok(()) },
    )
    .unwrap()
    .require_process_health();
    let mut readiness = host.readiness();
    let (peer, io) = tokio::io::duplex(16 * 1024);
    let server = tokio::spawn(host.serve(LocalWorkerIo::in_process(io), std::future::pending()));
    let mut client = connect(peer).await;
    let health = || wire::HealthRequest {
        request_id: "native-startup".into(),
    };
    assert_eq!(
        client.health(health()).await.unwrap_err().code(),
        Code::Unauthenticated
    );
    client.handshake(handshake()).await.unwrap();
    assert!(
        tokio::time::timeout(
            Duration::from_millis(60),
            readiness.wait_for(|state| *state == WorkerReadiness::Ready)
        )
        .await
        .is_err()
    );
    assert_eq!(*readiness.borrow(), WorkerReadiness::Probing);
    assert_eq!(
        client.health(health()).await.unwrap().into_inner().status,
        "starting"
    );
    tokio::time::timeout(
        Duration::from_secs(2),
        readiness.wait_for(|state| *state == WorkerReadiness::Ready),
    )
    .await
    .unwrap()
    .unwrap();
    drop(client);
    server.await.unwrap().unwrap();
}

#[tokio::test]
async fn published_profile_worker_waits_for_authenticated_startup_probe() {
    let config = ConfigManager::new();
    let (allow_probe, enabled) = oneshot::channel();
    let (start, mut started) = oneshot::channel();
    let host = LocalWorkerHost::with_published_profile(
        expected(),
        Arc::new(ReadOnlyFixture::default()),
        |_| {},
        &config.current(),
        None,
        async move {
            start.send(()).unwrap();
            enabled.await.map_err(|_| WorkerReadError)
        },
    )
    .unwrap();
    let mut readiness = host.readiness();
    assert_eq!(*readiness.borrow(), WorkerReadiness::WaitingForHandshake);
    let (peer, io) = tokio::io::duplex(16 * 1024);
    let task = tokio::spawn(host.serve(LocalWorkerIo::in_process(io), std::future::pending()));
    let mut client = connect(peer).await;
    let mut invalid = handshake();
    invalid.launch_nonce.clear();
    assert_eq!(
        client.handshake(invalid).await.unwrap_err().code(),
        Code::Unauthenticated
    );
    assert_eq!(*readiness.borrow(), WorkerReadiness::WaitingForHandshake);
    assert_eq!(started.try_recv(), Err(oneshot::error::TryRecvError::Empty));
    client.handshake(handshake()).await.unwrap();
    started.await.unwrap();
    assert_eq!(*readiness.borrow(), WorkerReadiness::Probing);
    assert_eq!(
        client
            .invoke(invocation("too-early", b"read"))
            .await
            .unwrap_err()
            .code(),
        Code::Unavailable
    );
    let starting = client
        .health(wire::HealthRequest {
            request_id: "startup".into(),
        })
        .await
        .unwrap();
    assert_eq!(starting.into_inner().status, "starting");
    allow_probe.send(()).unwrap();
    readiness
        .wait_for(|state| *state == WorkerReadiness::Ready)
        .await
        .unwrap();
    assert_eq!(
        client
            .invoke(invocation("ready", b"read"))
            .await
            .unwrap()
            .into_inner()
            .output,
        b"read"
    );
    drop(client);
    task.await.unwrap().unwrap();
    assert_eq!(*readiness.borrow(), WorkerReadiness::Closed);
}

#[tokio::test]
async fn published_profile_error_threshold_applies_to_worker_outcomes() {
    let mut config = ConfigManager::new();
    config
        .apply(
            "worker.yaml",
            "runtime:\n  plugin_health:\n    error_rate_percent: 100\n",
            UpdatePolicy::HotUpdate,
        )
        .unwrap();
    let host = LocalWorkerHost::with_published_profile(
        expected(),
        HealthFixture,
        |_| {},
        &config.current(),
        None,
        async { Ok(()) },
    )
    .unwrap();
    let publication = PublishedProfile::new(config.current());
    let updates = tokio::spawn(host.follow_health_profile(Some(publication.clone().into()), None));
    let mut readiness = host.readiness();
    let (peer, io) = tokio::io::duplex(16 * 1024);
    let task = tokio::spawn(host.serve(LocalWorkerIo::in_process(io), std::future::pending()));
    let mut client = connect(peer).await;
    client.handshake(handshake()).await.unwrap();
    readiness
        .wait_for(|state| *state == WorkerReadiness::Ready)
        .await
        .unwrap();

    let failed = client
        .invoke(invocation("failure", b"fail"))
        .await
        .unwrap()
        .into_inner();
    assert_eq!(failed.status, "failed");
    let health = client
        .health(wire::HealthRequest {
            request_id: "report".into(),
        })
        .await
        .unwrap()
        .into_inner();
    assert_eq!(health.error_rate, 1.0);
    assert_eq!(health.status, "healthy");

    let stricter = config
        .apply(
            "worker.yaml",
            "runtime:\n  plugin_health:\n    error_rate_percent: 5\n",
            UpdatePolicy::HotUpdate,
        )
        .unwrap();
    publication.publish(stricter.snapshot);
    tokio::time::timeout(Duration::from_secs(2), async {
        loop {
            let report = client
                .health(wire::HealthRequest {
                    request_id: "after-update".into(),
                })
                .await
                .unwrap()
                .into_inner();
            if report.status == "unhealthy" {
                assert_eq!(report.error_rate, 1.0);
                break;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .unwrap();
    assert_eq!(
        client
            .invoke(invocation("fenced", b"valid"))
            .await
            .unwrap_err()
            .code(),
        Code::Unavailable
    );

    drop(client);
    updates.abort();
    task.await.unwrap().unwrap();
}

#[tokio::test]
async fn configured_startup_timeout_reports_failure_and_closes_connection() {
    let mut config = ConfigManager::new();
    config
        .apply(
            "worker.yaml",
            "runtime:\n  health_probe_deadline_seconds: 1\n",
            UpdatePolicy::EraReplace,
        )
        .unwrap();
    let host = LocalWorkerHost::with_published_profile(
        expected(),
        Arc::new(ReadOnlyFixture::default()),
        |_| {},
        &config.current(),
        None,
        std::future::pending(),
    )
    .unwrap();
    let mut readiness = host.readiness();
    let (peer, io) = tokio::io::duplex(16 * 1024);
    let task = tokio::spawn(host.serve(LocalWorkerIo::in_process(io), std::future::pending()));
    let mut client = connect(peer).await;
    client.handshake(handshake()).await.unwrap();
    tokio::time::timeout(Duration::from_secs(3), async {
        readiness
            .wait_for(|state| *state == WorkerReadiness::ProbeTimedOut)
            .await
            .unwrap();
        task.await.unwrap().unwrap();
    })
    .await
    .unwrap();
    assert_eq!(*readiness.borrow(), WorkerReadiness::ProbeTimedOut);
}
