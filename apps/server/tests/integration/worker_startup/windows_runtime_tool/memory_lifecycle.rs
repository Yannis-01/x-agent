//! 用真实签名和原生进程验证 Worker Memory 的受管选版生命周期。

use super::*;
use codeagent_plugin_configuration_and_feature_flags::ProfileExt as _;

#[ignore = "V1 持久 Turn 引擎已由 9fb1d720 下线，夹具等待迁移到 V2 入口"]
#[tokio::test]
async fn worker_memory_reuses_confirmed_upgrade_revocation_and_restart() {
    let directory = tempfile::tempdir().unwrap();
    let data = directory.path();
    let (old, trust) = install_memory(data, "1.0.0", "allowlisted");
    let (new, _) = install_memory(data, "2.0.0", "allowlisted");
    let profile =
        Profile::from_yaml("memory", "runtime:\n  memory_retrieval_enabled: true\n").unwrap();
    let binding = WorkerBinding::parse_memory(&format!("fixture.worker@1.0.0#{old}")).unwrap();
    assert!(
        open(data, trust.clone(), binding.clone(), &Profile::default())
            .await
            .is_err()
    );
    let service = open(data, trust.clone(), binding.clone(), &profile)
        .await
        .unwrap();
    let (address, stop, running) = serve(service).await;
    assert_selected(address, &old, 0).await;
    let upgrade = confirmed_body(address, LAUNCHER, "upgrade", "ranker-v2", 0, "2.0.0", &new).await;
    assert_applied(manage(address, LAUNCHER, "upgrade", &upgrade).await, 1);
    assert_selected(address, &new, 1).await;

    let revoke = json!({
        "version":"1.0.0", "package_sha256":old, "reason":"ranker test",
        "confirm":true
    });
    let (status, receipt) = manage(address, LAUNCHER, "emergency-revoke", &revoke).await;
    assert_eq!(status, 200, "{receipt}");
    let rollback = json!({
        "request_id":"revoked-ranker", "idempotency_key":"revoked-ranker",
        "expected_revision":1, "target_version":"1.0.0", "package_sha256":old
    });
    let (status, body) = manage(address, LAUNCHER, "rollback", &rollback).await;
    assert!(status >= 400, "{body}");
    assert_selected(address, &new, 1).await;
    shutdown(stop, running).await;

    // 启动器仍写着原始摘要，受管记录恢复替代版，不创建已撤销进程。
    let restarted = open(data, trust, binding, &profile).await.unwrap();
    let (address, stop, running) = serve(restarted).await;
    assert_selected(address, &new, 1).await;
    shutdown(stop, running).await;
}

#[tokio::test]
async fn fixed_worker_memory_is_rejected_by_the_managed_binding() {
    let directory = tempfile::tempdir().unwrap();
    let (digest, trust) = install_memory(directory.path(), "1.0.0", "fixed");
    let binding = WorkerBinding::parse_memory(&format!("fixture.worker@1.0.0#{digest}")).unwrap();
    let profile =
        Profile::from_yaml("memory", "runtime:\n  memory_retrieval_enabled: true\n").unwrap();
    assert!(
        open(directory.path(), trust, binding, &profile)
            .await
            .is_err()
    );
}

fn install_memory(data: &Path, version: &str, policy: &str) -> (String, TrustedKeyRing) {
    let (archive, trust) = signed_fixture_version_with_policy(
        data,
        version,
        false,
        "memory.rank",
        false,
        false,
        policy,
    );
    let package = data.join(format!("memory-{version}.zip"));
    std::fs::write(&package, &archive).unwrap();
    install_local_plugin(data, &package, &trust).unwrap();
    (hex::encode(Sha256::digest(&archive)), trust)
}

async fn open(
    data: &Path,
    trust: TrustedKeyRing,
    binding: WorkerBinding,
    profile: &Profile,
) -> std::io::Result<LocalService> {
    LocalService::open_with_runtime(
        data,
        "127.0.0.1:0".parse().unwrap(),
        LAUNCHER,
        profile,
        trust,
        async |service| service.attach_installed_worker(binding, profile).await,
        |_| Ok(()),
    )
    .await
}

async fn serve(
    service: LocalService,
) -> (
    SocketAddr,
    oneshot::Sender<()>,
    tokio::task::JoinHandle<std::io::Result<()>>,
) {
    let expected_model = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let provider =
        LoopbackModelProvider::new(expected_model.local_addr().unwrap(), "unused", None).unwrap();
    let address = service.local_addr().unwrap();
    let gateway = service.artifact_gateway();
    let (stop, stopped) = oneshot::channel();
    let running = tokio::spawn(async move {
        let _listener = expected_model;
        service
            .serve_with_loopback_model(provider, gateway, None, async {
                let _ = stopped.await;
            })
            .await
    });
    (address, stop, running)
}

async fn assert_selected(address: SocketAddr, digest: &str, revision: u64) {
    let current = snapshot(address).await;
    assert_eq!(current["active_package_sha256"], digest);
    assert_eq!(current["revision"], revision);
    assert_eq!(current["worker_health"]["managed"], true);
    assert_eq!(current["worker_health"]["connection"], "ready");
}

async fn shutdown(
    stop: oneshot::Sender<()>,
    running: tokio::task::JoinHandle<std::io::Result<()>>,
) {
    stop.send(()).unwrap();
    timeout(Duration::from_secs(8), running)
        .await
        .unwrap()
        .unwrap()
        .unwrap();
}
