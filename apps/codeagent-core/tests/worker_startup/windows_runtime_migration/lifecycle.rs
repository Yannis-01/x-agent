//! 停用、回滚、重启均保留准确的已验签版本状态。

use super::*;

#[tokio::test]
async fn stateful_worker_rollback_and_disable_preserve_signed_state_across_restart() {
    let root = tempfile::tempdir().unwrap();
    let data = root.path();
    let (trust, old) = install(data, "1.0.0", SOURCE_SCHEMA);
    let (_, new) = install(data, "2.0.0", TARGET_SCHEMA);
    let (_, unrelated) = install(data, "3.0.0", TARGET_SCHEMA);
    let binding =
        || WorkerBinding::parse_stateful_control(&format!("fixture.worker@1.0.0#{old}")).unwrap();
    let seed = data.join("seed.json");
    std::fs::write(&seed, SOURCE).unwrap();
    core_bootstrap::initialize_local_worker_state(data, &binding(), &seed, trust.clone()).unwrap();
    let open = || open_with_binding(data, trust.clone(), binding());
    let server = serve_test(open().await.unwrap()).await;
    let initial = snapshot(server.address).await["revision"].as_u64().unwrap();
    change(&server, "upgrade", "yes-upgrade", initial, "2.0.0", &new).await;
    change(
        &server,
        "rollback",
        "yes-restore-old",
        initial + 1,
        "1.0.0",
        &old,
    )
    .await;
    let selected = snapshot(server.address).await;
    assert_eq!(selected["active_package_sha256"], old);
    assert_eq!(selected["previous_package_sha256"], new);
    server.stop().await;

    // 已签名但从未参与本次切换的包不能取代回执记录的上一版本。
    let record = data.join("plugins").join(format!(
        "active-{}.json",
        hex::encode(Sha256::digest(b"fixture.worker"))
    ));
    let original = std::fs::read(&record).unwrap();
    let mut forged: serde_json::Value = serde_json::from_slice(&original).unwrap();
    let false_previous = serde_json::json!({"version":"3.0.0","package_sha256":unrelated});
    forged["selection"]["previous"] = false_previous.clone();
    forged["selection"]["last_command"]["previous"] = false_previous;
    std::fs::write(&record, serde_json::to_vec(&forged).unwrap()).unwrap();
    assert!(open().await.is_err());
    std::fs::write(&record, original).unwrap();

    let server = serve_test(open().await.unwrap()).await;
    assert_same_runtime_selection(snapshot(server.address).await, selected);
    change(
        &server,
        "disable",
        "yes-disable",
        initial + 2,
        "1.0.0",
        &old,
    )
    .await;
    let disabled = snapshot(server.address).await;
    assert!(disabled["active_version"].is_null());
    assert_eq!(disabled["previous_package_sha256"], old);
    server.stop().await;

    let server = serve_test(open().await.unwrap()).await;
    assert_same_runtime_selection(snapshot(server.address).await, disabled);
    assert_eq!(
        std::fs::read_dir(data.join("worker-runtime"))
            .unwrap()
            .count(),
        0
    );
    change(
        &server,
        "rollback",
        "yes-enable",
        initial + 3,
        "1.0.0",
        &old,
    )
    .await;
    let enabled = snapshot(server.address).await;
    assert_eq!(enabled["active_package_sha256"], old);
    assert!(enabled["previous_version"].is_null());
    server.stop().await;

    let server = serve_test(open().await.unwrap()).await;
    assert_same_runtime_selection(snapshot(server.address).await, enabled);
    let store = SqliteStore::open(data.join("db/codeagent.sqlite")).unwrap();
    assert_eq!(
        store
            .load_plugin_state(pin(
                "1.0.0",
                &old,
                &hex::encode(Sha256::digest(SOURCE_SCHEMA))
            ))
            .unwrap()
            .unwrap()
            .json,
        SOURCE
    );
    assert_eq!(
        store
            .load_plugin_state(pin(
                "2.0.0",
                &new,
                &hex::encode(Sha256::digest(TARGET_SCHEMA))
            ))
            .unwrap()
            .unwrap()
            .json,
        MIGRATED
    );
    server.stop().await;
}

async fn change(
    server: &RunningService,
    action: &str,
    request: &str,
    revision: u64,
    version: &str,
    digest: &str,
) {
    let body = confirmed_body(
        server.address,
        LAUNCHER,
        action,
        request,
        revision,
        version,
        digest,
    )
    .await;
    assert_applied(
        manage(server.address, LAUNCHER, action, &body).await,
        revision + 1,
    );
    assert_applied(
        manage(server.address, LAUNCHER, action, &body).await,
        revision + 1,
    );
}

#[tokio::test]
async fn stateful_worker_disable_reconciles_a_lost_receipt_without_restarting_the_worker() {
    let root = tempfile::tempdir().unwrap();
    let data = root.path();
    let (trust, old) = install(data, "1.0.0", SOURCE_SCHEMA);
    let binding =
        || WorkerBinding::parse_stateful_control(&format!("fixture.worker@1.0.0#{old}")).unwrap();
    let seed = data.join("seed.json");
    std::fs::write(&seed, SOURCE).unwrap();
    core_bootstrap::initialize_local_worker_state(data, &binding(), &seed, trust.clone()).unwrap();
    let open = || open_with_binding(data, trust.clone(), binding());
    let server = serve_test(open().await.unwrap()).await;
    let revision = snapshot(server.address).await["revision"].as_u64().unwrap();
    let body = confirmed_body(
        server.address,
        LAUNCHER,
        "disable",
        "disable-lost-receipt",
        revision,
        "1.0.0",
        &old,
    )
    .await;
    let connection = rusqlite::Connection::open(data.join("db/codeagent.sqlite")).unwrap();
    // 只在终结事务阻断回执，保留签名选版文件与已确认的待对账命令。
    connection.execute_batch(
        "CREATE TRIGGER test_lost_disable_receipt BEFORE UPDATE OF receipt_json ON plugin_admin_intents
         BEGIN SELECT RAISE(ABORT, 'test lost disable receipt'); END;",
    ).unwrap();
    let (status, response) = manage(server.address, LAUNCHER, "disable", &body).await;
    assert_eq!(status, 409, "{response}");
    assert_eq!(
        response["detail"], "plugin command outcome requires reconciliation",
        "{response}"
    );
    server.stop().await;
    connection
        .execute_batch("DROP TRIGGER test_lost_disable_receipt")
        .unwrap();

    let server = serve_test(open().await.unwrap()).await;
    assert_applied(
        manage(server.address, LAUNCHER, "disable", &body).await,
        revision + 1,
    );
    let selected = snapshot(server.address).await;
    assert_eq!(selected["revision"], revision + 1);
    assert!(selected["active_version"].is_null());
    assert_eq!(selected["previous_package_sha256"], old);
    assert_eq!(
        std::fs::read_dir(data.join("worker-runtime"))
            .unwrap()
            .count(),
        0
    );
    server.stop().await;

    // 首次管理操作就是停用。即使选版文件丢失，离线导入也不能忽略已提交的停用记录。
    let record = data.join("plugins").join(format!(
        "active-{}.json",
        hex::encode(Sha256::digest(b"fixture.worker"))
    ));
    std::fs::remove_file(record).unwrap();
    let refused =
        core_bootstrap::initialize_local_worker_state(data, &binding(), &seed, trust).unwrap_err();
    assert_eq!(refused.kind(), std::io::ErrorKind::InvalidInput);
    assert_eq!(
        refused.to_string(),
        "initial state import conflicts with recorded plugin administration"
    );
}
