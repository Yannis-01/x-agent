//! 已签名 Worker 只能经宿主校验迁移 JSON，选版和状态在重启后可核对。

use super::{
    runtime_lifecycle::{LAUNCHER, assert_applied, confirmed_body, manage, snapshot},
    *,
};
use codeagent_plugin_session_management::storage::{PluginStatePin, SqliteStore};
use std::net::SocketAddr;
use tokio::{sync::oneshot, task::JoinHandle, time::timeout};

const SOURCE_SCHEMA: &[u8] = br#"{"type":"object","properties":{"counter":{"type":"integer"}},"required":["counter"],"additionalProperties":false}"#;
const TARGET_SCHEMA: &[u8] = br#"{"type":"object","properties":{"count":{"type":"integer"}},"required":["count"],"additionalProperties":false}"#;
const SOURCE: &[u8] = br#"{"counter":7}"#;
const MIGRATED: &[u8] = br#"{"count":8}"#;

#[path = "windows_runtime_migration/lifecycle.rs"]
mod lifecycle;

fn assert_same_runtime_selection(mut current: serde_json::Value, mut previous: serde_json::Value) {
    // 这里核对选版和连接状态，进程 CPU 与驻留内存在两次采样间可以变化。
    for snapshot in [&mut current, &mut previous] {
        if let Some(health) = snapshot
            .get_mut("worker_health")
            .and_then(serde_json::Value::as_object_mut)
        {
            health.remove("resources");
        }
    }
    assert_eq!(current, previous);
}

#[tokio::test]
async fn offline_worker_state_import_validates_trust_schema_identity_and_instance_lock() {
    let root = tempfile::tempdir().unwrap();
    let data = root.path();
    let (trust, digest) = install(data, "1.0.0", SOURCE_SCHEMA);
    let (_, other_digest) = install(data, "2.0.0", SOURCE_SCHEMA);
    let file = data.join("seed.json");
    let binding = || WorkerBinding::parse(&format!("fixture.worker@1.0.0#{digest}")).unwrap();
    std::fs::write(&file, br#"{"counter":"bad-type"}"#).unwrap();
    assert!(
        core_bootstrap::initialize_local_worker_state(data, &binding(), &file, trust.clone())
            .is_err()
    );
    assert!(!data.join("db/codeagent.sqlite").exists());
    std::fs::write(&file, SOURCE).unwrap();
    assert!(
        core_bootstrap::initialize_local_worker_state(
            data,
            &binding(),
            &file,
            TrustedKeyRing::default()
        )
        .is_err()
    );
    assert!(!data.join("db/codeagent.sqlite").exists());
    let wrong = WorkerBinding::parse(&format!("fixture.worker@1.0.0#{}", "ab".repeat(32))).unwrap();
    assert!(
        core_bootstrap::initialize_local_worker_state(data, &wrong, &file, trust.clone()).is_err()
    );
    assert!(!data.join("db/codeagent.sqlite").exists());

    core_bootstrap::initialize_local_worker_state(data, &binding(), &file, trust.clone()).unwrap();
    core_bootstrap::initialize_local_worker_state(data, &binding(), &file, trust.clone()).unwrap();
    let other = WorkerBinding::parse(&format!("fixture.worker@2.0.0#{other_digest}")).unwrap();
    assert!(
        core_bootstrap::initialize_local_worker_state(data, &other, &file, trust.clone()).is_err()
    );
    std::fs::write(&file, br#"{"counter":8}"#).unwrap();
    assert!(
        core_bootstrap::initialize_local_worker_state(data, &binding(), &file, trust.clone())
            .is_err()
    );
    let stored = SqliteStore::open(data.join("db/codeagent.sqlite")).unwrap();
    let schema = hex::encode(Sha256::digest(SOURCE_SCHEMA));
    assert_eq!(
        stored
            .load_plugin_state(pin("1.0.0", &digest, &schema))
            .unwrap()
            .unwrap()
            .json,
        SOURCE
    );
    drop(stored);

    std::fs::write(&file, SOURCE).unwrap();
    let running = start(data, trust.clone(), &digest).await;
    let refused =
        core_bootstrap::initialize_local_worker_state(data, &binding(), &file, trust).unwrap_err();
    assert_eq!(refused.kind(), std::io::ErrorKind::WouldBlock);
    running.stop().await;
}

#[tokio::test]
async fn native_state_migration_rejects_invalid_schema_and_recovers_committed_exact_package() {
    let root = tempfile::tempdir().unwrap();
    let data = root.path();
    let (trust, source_digest) = install(data, "1.0.0", SOURCE_SCHEMA);
    let (_, target_digest) = install(data, "2.0.0", TARGET_SCHEMA);
    let (_, invalid_digest) = install(data, "3.0.0", TARGET_SCHEMA);
    let seed = data.join("initial-state.json");
    std::fs::write(&seed, SOURCE).unwrap();
    let binding = WorkerBinding::parse(&format!("fixture.worker@1.0.0#{source_digest}")).unwrap();
    core_bootstrap::initialize_local_worker_state(data, &binding, &seed, trust.clone()).unwrap();
    let store = SqliteStore::open(data.join("db/codeagent.sqlite")).unwrap();
    let source_schema = hex::encode(Sha256::digest(SOURCE_SCHEMA));
    let target_schema = hex::encode(Sha256::digest(TARGET_SCHEMA));
    let source = pin("1.0.0", &source_digest, &source_schema);
    let target = pin("2.0.0", &target_digest, &target_schema);
    let invalid = pin("3.0.0", &invalid_digest, &target_schema);
    let original = store.load_plugin_state(source).unwrap().unwrap();

    let hydration = || {
        WorkerBinding::parse_stateful_control(&format!("fixture.worker@1.0.0#{source_digest}"))
            .unwrap()
    };
    let server = serve_test(
        open_with_binding(data, trust.clone(), hydration())
            .await
            .unwrap(),
    )
    .await;
    let initial = snapshot(server.address).await;
    let revision = initial["revision"].as_u64().unwrap();
    assert_eq!(initial["active_package_sha256"], source_digest);
    assert!(initial.get("state_sha256").is_none());
    assert_eq!(original.state_sha256, hex::encode(Sha256::digest(SOURCE)));

    // 候选返回了准确的输入/输出摘要，但没有通过签名 Schema 的类型约束。
    let rejected = confirmed_body(
        server.address,
        LAUNCHER,
        "upgrade",
        "invalid-state",
        revision,
        "3.0.0",
        &invalid_digest,
    )
    .await;
    let (status, response) = manage(server.address, LAUNCHER, "upgrade", &rejected).await;
    assert!([403, 409, 503].contains(&status), "{status} {response}");
    assert_same_runtime_selection(snapshot(server.address).await, initial);
    assert_eq!(store.load_plugin_state(source).unwrap().unwrap(), original);
    assert!(store.load_plugin_state(invalid).unwrap().is_none());

    let upgrade = confirmed_body(
        server.address,
        LAUNCHER,
        "upgrade",
        "migrate-state",
        revision,
        "2.0.0",
        &target_digest,
    )
    .await;
    assert_applied(
        manage(server.address, LAUNCHER, "upgrade", &upgrade).await,
        revision + 1,
    );
    assert_applied(
        manage(server.address, LAUNCHER, "upgrade", &upgrade).await,
        revision + 1,
    );
    let selected = snapshot(server.address).await;
    let saved = store.load_plugin_state(target).unwrap().unwrap();
    assert_eq!(saved.json, MIGRATED);
    assert_eq!(selected["active_package_sha256"], target_digest);
    assert!(selected.get("state_sha256").is_none());
    assert_eq!(saved.state_sha256, hex::encode(Sha256::digest(MIGRATED)));
    assert_eq!(store.load_plugin_state(source).unwrap().unwrap(), original);
    server.stop().await;
    assert!(
        core_bootstrap::initialize_local_worker_state(data, &binding, &seed, trust.clone())
            .is_err()
    );

    // 即使启动参数仍指定旧版，恢复也以已提交的新包和对应状态为准。
    let server = serve_test(
        open_with_binding(data, trust.clone(), hydration())
            .await
            .unwrap(),
    )
    .await;
    assert_same_runtime_selection(snapshot(server.address).await, selected);
    assert_eq!(
        store.load_plugin_state(target).unwrap().as_ref(),
        Some(&saved)
    );
    assert!(store.load_plugin_state(invalid).unwrap().is_none());
    server.stop().await;

    // 显式恢复绑定启动同一个已持久化版本，恢复 ACK 成功后才可就绪。
    let restored = open_with_binding(data, trust.clone(), hydration())
        .await
        .unwrap();
    restored.serve_until(async {}).await.unwrap();

    // 损坏命令摘要时，包身份与状态摘要仍然正确，但二者不足以证明原授权已提交。
    let selected_record = data.join("plugins").join(format!(
        "active-{}.json",
        hex::encode(Sha256::digest(b"fixture.worker"))
    ));
    let mut forged: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&selected_record).unwrap()).unwrap();
    forged["selection"]["last_command"]["command_digest"] = "ab".repeat(32).into();
    std::fs::write(&selected_record, serde_json::to_vec(&forged).unwrap()).unwrap();
    assert!(open(data, trust.clone(), &source_digest).await.is_err());
    std::fs::remove_file(selected_record).unwrap();
    assert!(open(data, trust, &source_digest).await.is_err());
    assert_eq!(store.load_plugin_state(target).unwrap(), Some(saved));
}

#[tokio::test]
async fn stateful_worker_stays_unavailable_on_wrong_revision_or_failed_health_after_restore() {
    // 4.0.0 确认错误 revision，5.0.0 确认正确但恢复后的探测仍报告 Starting。
    for version in ["4.0.0", "5.0.0"] {
        let data = tempfile::tempdir().unwrap();
        let (trust, digest) = install(data.path(), version, SOURCE_SCHEMA);
        let binding =
            WorkerBinding::parse_stateful_control(&format!("fixture.worker@{version}#{digest}"))
                .unwrap();
        let seed = data.path().join("initial-state.json");
        std::fs::write(&seed, SOURCE).unwrap();
        core_bootstrap::initialize_local_worker_state(data.path(), &binding, &seed, trust.clone())
            .unwrap();
        assert!(
            open_with_binding(data.path(), trust, binding)
                .await
                .is_err()
        );
        let status = StatusFile::new(data.path()).read().unwrap().unwrap();
        assert_eq!(status.reason_code, ReasonCode::RuntimeUnavailable);
        assert!(status.last_successful_start.is_none());
    }
}

fn pin<'a>(version: &'a str, digest: &'a str, schema: &'a str) -> PluginStatePin<'a> {
    PluginStatePin {
        plugin_id: "fixture.worker",
        plugin_version: version,
        package_sha256: digest,
        schema_sha256: schema,
    }
}

fn install(data: &Path, version: &str, schema: &[u8]) -> (TrustedKeyRing, String) {
    let (archive, trust) = signed_worker_archive(
        data,
        version,
        "fixture_reader",
        WorkerFixtureOptions {
            exit_after_probe: false,
            streaming: false,
            omit_health: false,
            replace_policy: "allowlisted",
            state_schema: Some(schema),
        },
    );
    let package = data.join(format!("migration-{version}.zip"));
    std::fs::write(&package, &archive).unwrap();
    install_local_plugin(data, &package, &trust).unwrap();
    (trust, hex::encode(Sha256::digest(archive)))
}

struct RunningService {
    address: SocketAddr,
    stop: oneshot::Sender<()>,
    task: JoinHandle<std::io::Result<()>>,
}

impl RunningService {
    async fn stop(self) {
        self.stop.send(()).unwrap();
        timeout(Duration::from_secs(8), self.task)
            .await
            .unwrap()
            .unwrap()
            .unwrap();
    }
}

async fn start(data: &Path, trust: TrustedKeyRing, source_digest: &str) -> RunningService {
    let service = open(data, trust, source_digest).await.unwrap();
    serve_test(service).await
}

async fn serve_test(service: LocalService) -> RunningService {
    let address = service.local_addr().unwrap();
    let (stop, stopped) = oneshot::channel();
    let task = tokio::spawn(service.serve_until(async {
        let _ = stopped.await;
    }));
    RunningService {
        address,
        stop,
        task,
    }
}

async fn open(
    data: &Path,
    trust: TrustedKeyRing,
    source_digest: &str,
) -> std::io::Result<LocalService> {
    let binding = WorkerBinding::parse(&format!("fixture.worker@1.0.0#{source_digest}")).unwrap();
    open_with_binding(data, trust, binding).await
}

async fn open_with_binding(
    data: &Path,
    trust: TrustedKeyRing,
    binding: WorkerBinding,
) -> std::io::Result<LocalService> {
    let profile = Profile::default();
    LocalService::open_with_runtime(
        data,
        "127.0.0.1:0".parse().unwrap(),
        LAUNCHER,
        &profile,
        trust,
        async |service| service.attach_installed_worker(binding, &profile).await,
        |_| Ok(()),
    )
    .await
}
