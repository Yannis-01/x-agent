//! 撤销历史只恢复管理面，启动和替换均不能运行被撤销的签名包。

use super::*;
use codeagent_plugin_extension_management::PluginPackagePin;
use codeagent_plugin_session_management::storage::{PluginStatePin, SqliteStore};

#[tokio::test]
async fn revoked_worker_bootstrap_is_replaced_explicitly_after_restart() {
    replace_after_restart(false).await;
}

#[tokio::test]
async fn revoked_worker_durable_selection_is_replaced_explicitly_after_restart() {
    replace_after_restart(true).await;
}

#[ignore = "V1 持久 Turn 引擎已由 9fb1d720 下线，夹具等待迁移到 V2 入口"]
#[tokio::test]
async fn revoked_worker_provider_recovers_management_and_serves_only_the_replacement() {
    let directory = tempfile::tempdir().unwrap();
    let data = directory.path();
    let (previous, trust) = install_provider(data, "1.0.0");
    let (candidate, _) = install_provider(data, "2.0.0");
    let binding =
        WorkerBinding::parse_provider(&format!("fixture.worker@1.0.0#{previous}")).unwrap();
    revoke_exact(data, trust.clone(), "1.0.0", &previous).await;
    let service = open(data, trust, Some(binding), true).await.unwrap();
    assert!(service.has_online_worker_provider());
    assert_no_staged_worker(data);
    let address = service.local_addr().unwrap();
    let gateway = service.artifact_gateway();
    let (stop, stopped) = oneshot::channel();
    let server = tokio::spawn(service.serve_with_online_worker_provider(gateway, async {
        let _ = stopped.await;
    }));
    submit_input(address, "before-provider-replacement", "hello").await;
    let store = SqliteStore::open(data.join("db/codeagent.sqlite")).unwrap();
    retry::wait_for_state(&store, "before-provider-replacement-turn-1", 0, "Failed").await;
    let promote = confirmed_body(
        address,
        LAUNCHER,
        "upgrade",
        "replace-provider",
        0,
        "2.0.0",
        &candidate,
    )
    .await;
    assert_applied(manage(address, LAUNCHER, "upgrade", &promote).await, 1);
    submit_input(address, "after-provider-revoke", "hello").await;
    verify_completion(address, "after-provider-revoke").await;
    assert_eq!(snapshot(address).await["active_package_sha256"], candidate);
    shutdown(stop, server).await;
}

#[ignore = "V1 持久 Turn 引擎已由 9fb1d720 下线，夹具等待迁移到 V2 入口"]
#[tokio::test]
async fn revoked_worker_with_private_state_uses_only_committed_snapshot_for_replacement() {
    replace_private_state(true).await;
}

#[ignore = "V1 持久 Turn 引擎已由 9fb1d720 下线，夹具等待迁移到 V2 入口"]
#[tokio::test]
async fn revoked_worker_with_private_state_can_be_replaced_after_live_detach() {
    replace_private_state(false).await;
}

async fn replace_private_state(restart_before_replacement: bool) {
    let directory = tempfile::tempdir().unwrap();
    let data = directory.path();
    let (binding, trust, previous) = stateful::install_stateful(data, 30);
    let schema = stateful_activation::COUNT;
    let (candidate, _) = stateful_activation::install_stateful(data, "2.0.0", schema);

    let service = open(data, trust.clone(), Some(binding.clone()), true)
        .await
        .unwrap();
    let model_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let provider =
        LoopbackModelProvider::new(model_listener.local_addr().unwrap(), "fixture", None).unwrap();
    let model = tokio::spawn(async move {
        let routes = Router::new().route("/v1/chat/completions", post(stateful::model_reply));
        axum::serve(model_listener, routes).await.unwrap();
    });
    let address = service.local_addr().unwrap();
    let gateway = service.artifact_gateway();
    let (stop, stopped) = oneshot::channel();
    let task = tokio::spawn(
        service.serve_with_loopback_model(provider, gateway, None, async {
            let _ = stopped.await;
        }),
    );
    submit(address, "state-before-revoke").await;
    verify_completion(address, "state-before-revoke").await;
    model.abort();

    let (address, stop, task) = if restart_before_replacement {
        shutdown(stop, task).await;
        revoke_exact(data, trust.clone(), "1.0.0", &previous).await;
        let service = open(data, trust.clone(), Some(binding.clone()), true)
            .await
            .unwrap();
        serve(service)
    } else {
        revoke_running(address, "1.0.0", &previous).await;
        timeout(Duration::from_secs(6), async {
            while !snapshot(address).await["active_package_sha256"].is_null() {
                tokio::time::sleep(Duration::from_millis(15)).await;
            }
        })
        .await
        .expect("监督器撤下尚无持久选版的状态型 Worker");
        (address, stop, task)
    };
    assert_no_staged_worker(data);
    let promote = confirmed_body(
        address,
        LAUNCHER,
        "upgrade",
        "recover-state",
        0,
        "2.0.0",
        &candidate,
    )
    .await;
    assert_applied(manage(address, LAUNCHER, "upgrade", &promote).await, 1);
    let store = SqliteStore::open(data.join("db/codeagent.sqlite")).unwrap();
    let migrated = store
        .load_plugin_business_state(PluginStatePin {
            plugin_id: "fixture.worker",
            plugin_version: "2.0.0",
            package_sha256: &candidate,
            schema_sha256: &hex::encode(Sha256::digest(schema)),
        })
        .unwrap()
        .unwrap();
    assert_eq!(migrated.state.json, br#"{"count":9}"#);
    shutdown(stop, task).await;
    let service = open(data, trust, Some(binding), true).await.unwrap();
    let (address, stop, task) = serve(service);
    assert_eq!(
        snapshot(address).await["worker_health"]["connection"],
        "ready"
    );
    shutdown(stop, task).await;
}

#[tokio::test]
async fn revoked_worker_ordinary_revocation_cannot_enable_a_historical_baseline() {
    let directory = tempfile::tempdir().unwrap();
    let data = directory.path();
    let (digest, trust) = install(data, "1.0.0");
    core_bootstrap::revoke_local_plugin(
        data,
        "fixture.worker",
        &PluginPackagePin {
            version: "1.0.0".into(),
            package_sha256: digest.clone(),
        },
        "offline signature revocation",
        &trust,
    )
    .unwrap();
    let binding =
        WorkerBinding::parse_text_tool(&format!("uppercase=fixture.worker@1.0.0#{digest}"))
            .unwrap();
    assert!(open(data, trust, Some(binding), true).await.is_err());
}

async fn replace_after_restart(promoted: bool) {
    let directory = tempfile::tempdir().unwrap();
    let data = directory.path();
    let (seed, trust) = install(data, "1.0.0");
    let (candidate, _) = install(data, "3.0.0");
    let binding =
        WorkerBinding::parse_text_tool(&format!("uppercase=fixture.worker@1.0.0#{seed}")).unwrap();
    let (revoked_version, revoked_digest, revision) = if promoted {
        let (promoted, _) = install(data, "2.0.0");
        let service = open(data, trust.clone(), Some(binding.clone()), true)
            .await
            .unwrap();
        let (address, stop, server) = serve(service);
        let promote =
            confirmed_body(address, LAUNCHER, "upgrade", "prior", 0, "2.0.0", &promoted).await;
        assert_applied(manage(address, LAUNCHER, "upgrade", &promote).await, 1);
        shutdown(stop, server).await;
        ("2.0.0", promoted, 1)
    } else {
        ("1.0.0", seed, 0)
    };
    revoke_exact(data, trust.clone(), revoked_version, &revoked_digest).await;
    if !promoted {
        let wrong = WorkerBinding::parse_text_tool(&format!(
            "uppercase=fixture.worker@1.0.0#{}",
            "0".repeat(64)
        ))
        .unwrap();
        assert!(open(data, trust.clone(), Some(wrong), true).await.is_err());
        assert!(
            open(data, trust.clone(), Some(binding.clone()), false)
                .await
                .is_err()
        );
        let fixed_replacement =
            WorkerBinding::parse_text_tool(&format!("uppercase=fixture.worker@3.0.0#{candidate}"))
                .unwrap();
        let service = open(data, trust.clone(), Some(fixed_replacement), false)
            .await
            .unwrap();
        assert!(service.verified_worker_text_tool().is_some());
        let (_, stop, server) = serve(service);
        shutdown(stop, server).await;
    }
    let recovered = open(data, trust.clone(), Some(binding.clone()), true)
        .await
        .expect("历史包只作为受管选版替换基准");
    assert_no_staged_worker(data);
    let (address, stop, server) = serve(recovered);
    let historical = snapshot(address).await;
    assert_eq!(historical["revision"], revision);
    assert_eq!(historical["active_package_sha256"], revoked_digest);
    assert_ne!(historical["worker_health"]["connection"], "ready");
    let promote = confirmed_body(
        address, LAUNCHER, "upgrade", "new", revision, "3.0.0", &candidate,
    )
    .await;
    assert_applied(
        manage(address, LAUNCHER, "upgrade", &promote).await,
        revision + 1,
    );
    let switched = snapshot(address).await;
    assert_eq!(switched["active_package_sha256"], candidate);
    assert_eq!(switched["previous_package_sha256"], revoked_digest);
    assert_eq!(switched["worker_health"]["connection"], "ready");
    let rollback = json!({
        "request_id":"rollback-revoked", "idempotency_key":"rollback-revoked",
        "expected_revision":revision + 1, "target_version":revoked_version,
        "package_sha256":revoked_digest
    });
    let (code, result) = manage(address, LAUNCHER, "rollback", &rollback).await;
    assert!(code >= 400, "{result}");
    shutdown(stop, server).await;

    let restarted = open(data, trust, Some(binding), true).await.unwrap();
    let (address, stop, server) = serve(restarted);
    let recovered = snapshot(address).await;
    assert_eq!(recovered["active_package_sha256"], candidate);
    assert_eq!(recovered["worker_health"]["connection"], "ready");
    shutdown(stop, server).await;
}

fn install_provider(data: &Path, version: &str) -> (String, TrustedKeyRing) {
    let (archive, trust) =
        signed_fixture_version(data, version, false, "offline_model", false, false);
    let package = data.join(format!("provider-{version}.zip"));
    std::fs::write(&package, &archive).unwrap();
    install_local_plugin(data, &package, &trust).unwrap();
    (hex::encode(Sha256::digest(&archive)), trust)
}

async fn revoke_exact(data: &Path, trust: TrustedKeyRing, version: &str, digest: &str) {
    // 真实原生启动器撤销，无已绑定实例的服务不会改写管理选版。
    let service = open(data, trust, None, false).await.unwrap();
    let (address, stop, server) = serve(service);
    revoke_running(address, version, digest).await;
    shutdown(stop, server).await;
}

async fn revoke_running(address: SocketAddr, version: &str, digest: &str) {
    let revoke = json!({
        "version":version,
        "package_sha256":digest,
        "reason":"isolate archived Worker",
        "confirm":true
    });
    let (code, receipt) = manage(address, LAUNCHER, "emergency-revoke", &revoke).await;
    assert_eq!(code, 200, "{receipt}");
}

fn assert_no_staged_worker(data: &Path) {
    match std::fs::read_dir(data.join("worker-runtime")) {
        Ok(mut entries) => assert!(entries.next().is_none(), "不能启动已撤销包"),
        Err(error) => assert_eq!(error.kind(), std::io::ErrorKind::NotFound),
    }
}

async fn open(
    data: &Path,
    trust: TrustedKeyRing,
    binding: Option<WorkerBinding>,
    managed: bool,
) -> std::io::Result<LocalService> {
    let profile = Profile::default();
    LocalService::open_with_runtime(
        data,
        "127.0.0.1:0".parse().unwrap(),
        LAUNCHER,
        &profile,
        trust,
        async |service| match binding {
            Some(binding) if managed => {
                service
                    .attach_installed_online_worker(binding, &profile)
                    .await
            }
            Some(binding) => service.attach_installed_worker(binding, &profile).await,
            None => Ok(()),
        },
        |_| Ok(()),
    )
    .await
}

fn serve(
    service: LocalService,
) -> (
    SocketAddr,
    oneshot::Sender<()>,
    tokio::task::JoinHandle<std::io::Result<()>>,
) {
    let address = service.local_addr().unwrap();
    let (stop, stopped) = oneshot::channel();
    let runner = tokio::spawn(service.serve_until(async {
        let _ = stopped.await;
    }));
    (address, stop, runner)
}

async fn shutdown(stop: oneshot::Sender<()>, server: tokio::task::JoinHandle<std::io::Result<()>>) {
    stop.send(()).unwrap();
    timeout(Duration::from_secs(8), server)
        .await
        .unwrap()
        .unwrap()
        .unwrap();
}
