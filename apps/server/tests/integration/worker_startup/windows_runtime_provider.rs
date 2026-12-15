//! 使用持久调用账本验证原生 Provider 的在线切换。

use super::super::{
    runtime_lifecycle::{LAUNCHER, assert_applied, confirmed_body, manage, snapshot},
    *,
};
use super::http;
use codeagent_plugin_session_management::storage::{
    PluginAdminAdmission, PluginAdminIntent, SqliteStore,
};
use serde_json::json;
use std::net::SocketAddr;
use tokio::{sync::oneshot, time::timeout};

#[ignore = "V1 持久 Turn 引擎已由 9fb1d720 下线，夹具等待迁移到 V2 入口"]
#[tokio::test]
async fn unresolved_startup_intent_keeps_selected_provider_without_accepting_another_change() {
    let data = tempfile::tempdir().unwrap();
    let (old, trust) = install(data.path(), "1.0.0");
    let (new, _) = install(data.path(), "2.0.0");
    let db = data.path().join("db");
    std::fs::create_dir(&db).unwrap();
    let store = SqliteStore::open(db.join("codeagent.sqlite")).unwrap();
    let command = PluginAdminIntent {
        action: "upgrade",
        plugin_id: "fixture.worker",
        target_version: "2.0.0",
        package_sha256: &new,
        expected_revision: 0,
        request_id: "unresolved",
        idempotency_key: "unresolved",
        confirmation_digest: &"b".repeat(64),
        subject_id: "launcher",
        device_id: None,
    };
    assert!(matches!(
        store.begin_plugin_admin(command, || true).unwrap(),
        PluginAdminAdmission::New
    ));
    drop(store);
    let service = open_provider(data.path(), trust, &old).await;
    let address = service.local_addr().unwrap();
    let gateway = service.artifact_gateway();
    let (stop, stopped) = oneshot::channel();
    let server = tokio::spawn(service.serve_with_online_worker_provider(gateway, async {
        let _ = stopped.await;
    }));
    complete(address, "startup-active").await;
    let result = manage(
        address,
        LAUNCHER,
        "upgrade",
        &json!({
            "request_id":"second", "idempotency_key":"second", "expected_revision":0,
            "target_version":"2.0.0", "package_sha256":new,
        }),
    )
    .await;
    assert_eq!(result.0, 503, "{}", result.1);
    assert_eq!(snapshot(address).await["revision"], 0);
    stop.send(()).unwrap();
    timeout(Duration::from_secs(8), server)
        .await
        .unwrap()
        .unwrap()
        .unwrap();
}

#[ignore = "V1 持久 Turn 引擎已由 9fb1d720 下线，夹具等待迁移到 V2 入口"]
#[tokio::test]
async fn online_worker_provider_dispatches_the_published_version() {
    let data = tempfile::tempdir().unwrap();
    let (old, trust) = install(data.path(), "1.0.0");
    let (new, _) = install(data.path(), "2.0.0");
    let service = open_provider(data.path(), trust, &old).await;
    assert!(service.has_online_worker_provider());
    let address = service.local_addr().unwrap();
    let gateway = service.artifact_gateway();
    let (stop, stopped) = oneshot::channel();
    let server = tokio::spawn(service.serve_with_online_worker_provider(gateway, async {
        let _ = stopped.await;
    }));
    complete(address, "before").await;
    let revision = snapshot(address).await["revision"].as_u64().unwrap();
    let promote = confirmed_body(
        address,
        LAUNCHER,
        "upgrade",
        "provider-upgrade",
        revision,
        "2.0.0",
        &new,
    )
    .await;
    assert_applied(
        manage(address, LAUNCHER, "upgrade", &promote).await,
        revision + 1,
    );
    complete(address, "after").await;
    let disable = confirmed_body(
        address,
        LAUNCHER,
        "disable",
        "provider-disable",
        revision + 1,
        "2.0.0",
        &new,
    )
    .await;
    assert_applied(
        manage(address, LAUNCHER, "disable", &disable).await,
        revision + 2,
    );
    let path = submit(address, "disabled").await;
    timeout(Duration::from_secs(5), async {
        loop {
            let events = http(address, "GET", &format!("{path}/events"), "").await;
            assert!(!events.contains("TurnCompleted"), "{events}");
            if events.contains("TurnFailed") {
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .unwrap();
    let db = rusqlite::Connection::open(data.path().join("db/codeagent.sqlite")).unwrap();
    for (session, version, digest) in [("before", "1.0.0", old), ("after", "2.0.0", new)] {
        let actual: (String, String) = db.query_row(
            "SELECT plugin_version, config_digest FROM turn_text_provider_bindings JOIN turns USING(turn_id) WHERE turns.session_id = ?1",
            [session], |row| Ok((row.get(0)?, row.get(1)?)),
        ).unwrap();
        assert_eq!(actual, (version.to_owned(), digest));
    }
    // 停用时接纳的 Turn 固定不可用状态，后续重新启用也不能换用新模型。
    let disabled: (String, String, String) = db
        .query_row(
            "SELECT binding.plugin_id, binding.plugin_version, binding.config_digest
         FROM turn_text_provider_bindings binding JOIN turns USING(turn_id)
         WHERE turns.session_id = 'disabled'",
            [],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        )
        .unwrap();
    assert_eq!(
        disabled,
        (
            "fixture.worker".into(),
            "unavailable".into(),
            "0".repeat(64)
        )
    );
    let model_calls: i64 = db.query_row(
        "SELECT COUNT(*) FROM invocations JOIN turns USING(turn_id) WHERE turns.session_id = 'disabled'",
        [], |row| row.get(0),
    ).unwrap();
    assert_eq!(model_calls, 0);
    stop.send(()).unwrap();
    timeout(Duration::from_secs(8), server)
        .await
        .unwrap()
        .unwrap()
        .unwrap();
}

async fn open_provider(data: &Path, trust: TrustedKeyRing, initial_digest: &str) -> LocalService {
    let binding =
        WorkerBinding::parse_provider(&format!("fixture.worker@1.0.0#{initial_digest}")).unwrap();
    let profile = Profile::default();
    LocalService::open_with_runtime(
        data,
        "127.0.0.1:0".parse().unwrap(),
        LAUNCHER,
        &profile,
        trust,
        async |service| {
            service
                .attach_installed_online_worker(binding, &profile)
                .await
        },
        |_| Ok(()),
    )
    .await
    .unwrap()
}

fn install(data: &Path, version: &str) -> (String, TrustedKeyRing) {
    let (zip, trust) = signed_fixture_version(data, version, false, "offline_model", false, false);
    let package = data.join(format!("provider-{version}.zip"));
    std::fs::write(&package, &zip).unwrap();
    install_local_plugin(data, &package, &trust).unwrap();
    (hex::encode(Sha256::digest(&zip)), trust)
}

async fn submit(address: SocketAddr, session: &str) -> String {
    let body = serde_json::json!({"session_id": session}).to_string();
    assert!(
        http(address, "POST", "/api/v1/sessions", &body)
            .await
            .starts_with("HTTP/1.1 201")
    );
    let path = format!("/api/v1/sessions/{session}");
    let result = http(address, "POST", &format!("{path}/turns"),
        r#"{"request_id":"submit","idempotency_key":"submit","input":"hello","client_capabilities":[]}"#,
    ).await;
    assert!(result.starts_with("HTTP/1.1 202"), "{result}");
    path
}

async fn complete(address: SocketAddr, session: &str) {
    let path = submit(address, session).await;
    timeout(Duration::from_secs(5), async {
        loop {
            let events = http(address, "GET", &format!("{path}/events"), "").await;
            assert!(!events.contains("TurnFailed"), "{events}");
            if events.contains("TurnCompleted") {
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .unwrap();
}
