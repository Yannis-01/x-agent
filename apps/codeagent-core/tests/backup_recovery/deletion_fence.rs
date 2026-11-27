//! 验证旧备份留存时，主库损坏不会从本机恢复入口重新暴露已删除会话。

use super::*;

#[tokio::test]
async fn confirmed_deletion_skips_an_older_image_containing_the_session() {
    let temp = tempfile::tempdir().unwrap();
    let data = temp.path();
    let addr = || "127.0.0.1:0".parse().unwrap();
    let seed = SqliteStore::open_in_memory().unwrap();
    seed.create_workspace(
        "w",
        "local-user",
        "../../crates/core/runtime/bootstrap",
        "p",
        NOW,
    )
    .unwrap();
    seed.create_session("survives", "w", "c", NOW, NOW).unwrap();
    seed.save_snapshot(
        "surviving-snapshot",
        "survives",
        0,
        "{}",
        "digest",
        "v1",
        NOW,
    )
    .unwrap();
    let independent = tempfile::tempdir().unwrap();
    let safe = independent.path().join("daily-2026-11-20");
    save_image(&seed, &safe);
    seed.create_session("do-not-restore", "w", "c", NOW, NOW)
        .unwrap();
    seed.save_snapshot(
        "prior-snapshot",
        "do-not-restore",
        0,
        "{}",
        "digest",
        "v1",
        NOW,
    )
    .unwrap();
    let older_deleted = independent.path().join("daily-2026-11-21");
    save_image(&seed, &older_deleted);

    let service = LocalService::open(data, addr(), TOKEN).await.unwrap();
    let address = service.local_addr().unwrap();
    let (stop, stopping) = oneshot::channel();
    let task = tokio::spawn(service.serve_until(async {
        let _ = stopping.await;
    }));
    assert!(
        request(
            address,
            "POST",
            "/api/v1/sessions",
            r#"{"session_id":"do-not-restore"}"#
        )
        .await
        .starts_with("HTTP/1.1 201")
    );
    let deletion = "/api/v1/sessions/do-not-restore/delete";
    let mut command =
        serde_json::json!({"request_id":"del", "idempotency_key":"del", "state_version":0});
    let preview = request(address, "POST", deletion, &command.to_string()).await;
    assert!(preview.starts_with("HTTP/1.1 202"), "{preview}");
    let (_, preview_body) = preview.split_once("\r\n\r\n").unwrap();
    command["confirmation_token"] =
        serde_json::from_str::<Value>(preview_body).unwrap()["confirmation_token"].clone();
    let confirmed = request(address, "POST", deletion, &command.to_string()).await;
    assert!(confirmed.starts_with("HTTP/1.1 202"), "{confirmed}");
    let reuse = request(
        address,
        "POST",
        "/api/v1/sessions",
        r#"{"session_id":"do-not-restore"}"#,
    )
    .await;
    assert!(reuse.starts_with("HTTP/1.1 409"), "{reuse}");
    stop.send(()).unwrap();
    task.await.unwrap().unwrap();

    // 以测试专用目录替换自动采集目录，模拟只有删除前镜像留存的情况。
    let automatic = data.join("backups");
    fs::rename(&automatic, data.join("retained-automatic")).unwrap();
    fs::create_dir(&automatic).unwrap();
    for image in [safe, older_deleted] {
        fs::rename(&image, automatic.join(image.file_name().unwrap())).unwrap();
    }
    let original = automatic.join("daily-2026-11-21/database.sqlite");
    let contents = fs::read(&original).unwrap();
    fs::write(data.join("db/codeagent.sqlite"), b"damaged primary").unwrap();

    let service = LocalService::open(data, addr(), TOKEN).await.unwrap();
    let address = service.local_addr().unwrap();
    let (stop, stopping) = oneshot::channel();
    let task = tokio::spawn(service.serve_until(async {
        let _ = stopping.await;
    }));
    let hidden = request(
        address,
        "GET",
        "/api/v1/sessions/do-not-restore/snapshot",
        "",
    )
    .await;
    assert!(hidden.starts_with("HTTP/1.1 404"), "{hidden}");
    let unaffected = request(address, "GET", "/api/v1/sessions/survives/snapshot", "").await;
    assert!(unaffected.contains("surviving-snapshot"), "{unaffected}");
    assert_eq!(fs::read(&original).unwrap(), contents);
    stop.send(()).unwrap();
    task.await.unwrap().unwrap();

    // 仅余相冲突的历史镜像时，仍保留原件并拒绝恢复。
    fs::rename(
        automatic.join("daily-2026-11-20"),
        independent.path().join("retained-unrelated"),
    )
    .unwrap();
    assert!(LocalService::open(data, addr(), TOKEN).await.is_err());
    assert_eq!(
        StatusFile::new(data).read().unwrap().unwrap().reason_code,
        ReasonCode::StorageUnavailable
    );
    assert_eq!(fs::read(&original).unwrap(), contents);
}

fn save_image(store: &SqliteStore, dir: &std::path::Path) {
    fs::create_dir(dir).unwrap();
    store
        .create_backup(dir.join("database.sqlite"))
        .unwrap()
        .write_json(dir.join("manifest.json"))
        .unwrap();
}

#[tokio::test]
async fn healthy_upgrade_backfills_an_expired_receipt_before_a_later_primary_failure() {
    use codeagent_plugin_session_management::storage::{SessionDeletion, SessionDeletionFence};

    let temp = tempfile::tempdir().unwrap();
    let data = temp.path();
    let database = data.join("db/codeagent.sqlite");
    let fence_path = data.join("db/session-deletion-fences.sqlite");
    let historical = data.join("pre-upgrade-backups");
    fs::create_dir_all(database.parent().unwrap()).unwrap();
    fs::create_dir(&historical).unwrap();
    let store = SqliteStore::open(&database).unwrap();
    store
        .create_workspace(
            "w",
            "local-user",
            "../../crates/core/runtime/bootstrap",
            "p",
            NOW,
        )
        .unwrap();
    store.create_session("reused", "w", "c", NOW, NOW).unwrap();
    store
        .save_snapshot("reused-live", "reused", 0, "{}", "digest", "v1", NOW)
        .unwrap();
    save_image(&store, &historical.join("daily-2026-11-20"));
    store.create_session("expired", "w", "c", NOW, NOW).unwrap();
    store
        .save_snapshot("never-restore", "expired", 0, "{}", "digest", "v1", NOW)
        .unwrap();
    save_image(&store, &historical.join("daily-2026-11-21"));
    let command = SessionDeletion {
        session_id: "expired",
        owner_id: "local-user",
        expected_version: 0,
        request_id: "expired-confirmation",
        idempotency_key: "expired-confirmation",
    };
    store.prepare_session_deletion(command, &[9; 32]).unwrap();
    store
        .confirm_session_deletion(command, &[9; 32], NOW)
        .unwrap();
    drop(store);
    let connection = rusqlite::Connection::open(&database).unwrap();
    connection
        .execute_batch(
            "UPDATE session_delete_receipts SET expires_at = 1 WHERE session_id = 'expired';
         INSERT INTO session_delete_receipts VALUES('reused', 'older', zeroblob(32), 1, 1);",
        )
        .unwrap();
    drop(connection);
    assert!(!fence_path.exists());

    let listener = "127.0.0.1:0".parse().unwrap();
    let upgraded = LocalService::open(data, listener, TOKEN).await.unwrap();
    upgraded.serve_until(async {}).await.unwrap();
    let fence = SessionDeletionFence::open(&fence_path).unwrap();
    assert!(fence.contains("expired").unwrap());
    assert!(!fence.contains("reused").unwrap());
    drop(fence);
    fs::rename(data.join("backups"), data.join("post-upgrade-backups")).unwrap();
    fs::rename(historical, data.join("backups")).unwrap();

    fs::write(&database, b"damaged primary after upgrade").unwrap();
    let recovered = LocalService::open(data, listener, TOKEN).await.unwrap();
    let address = recovered.local_addr().unwrap();
    let (stop, signal) = oneshot::channel();
    let task = tokio::spawn(recovered.serve_until(async {
        let _ = signal.await;
    }));
    let hidden = request(address, "GET", "/api/v1/sessions/expired/snapshot", "").await;
    assert!(hidden.starts_with("HTTP/1.1 404"), "{hidden}");
    let live = request(address, "GET", "/api/v1/sessions/reused/snapshot", "").await;
    assert!(live.contains("reused-live"), "{live}");
    stop.send(()).unwrap();
    task.await.unwrap().unwrap();

    // 完成过健康启动的实例丢失主库时，仍按恢复流程启动，不能创建空库承接写入。
    fs::rename(&database, data.join("damaged-primary.saved")).unwrap();
    let recovered = LocalService::open(data, listener, TOKEN).await.unwrap();
    assert_eq!(
        StatusFile::new(data).read().unwrap().unwrap().state,
        ServiceState::Maintenance
    );
    assert!(!database.exists());
    recovered.serve_until(async {}).await.unwrap();

    fs::rename(
        data.join("backups/daily-2026-11-20"),
        data.join("retained-safe"),
    )
    .unwrap();
    assert!(LocalService::open(data, listener, TOKEN).await.is_err());
    assert!(!database.exists());
}
