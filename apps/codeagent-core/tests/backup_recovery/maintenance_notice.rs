//! 在真实监听入口验证维护确认保留数据库原始证据。

use super::*;
use serde_json::json;

const LIST: &str = "/api/v1/notifications";

#[tokio::test]
async fn maintenance_notice_is_launcher_only_and_does_not_mutate_recovery_sources() {
    let tmp = tempfile::tempdir().unwrap();
    let data = tmp.path();
    let backup_dir = data.join("backups/daily-2026-11-22");
    fs::create_dir_all(&backup_dir).unwrap();
    let store = SqliteStore::open_in_memory().unwrap();
    let devices = core_bootstrap::device_credentials::create_credentials(store.clone()).unwrap();
    devices
        .register_device("old", "local-user", "test-ref")
        .unwrap();
    let old = devices
        .issue_token(
            "old",
            &[TokenScope::Read, TokenScope::Write],
            Duration::from_secs(60),
        )
        .unwrap();
    let image = backup_dir.join("database.sqlite");
    store
        .create_backup(&image)
        .unwrap()
        .write_json(backup_dir.join("manifest.json"))
        .unwrap();
    let original_image = fs::read(image).unwrap();
    let db = data.join("db");
    fs::create_dir_all(&db).unwrap();
    let damaged = db.join("codeagent.sqlite");
    fs::write(&damaged, b"invalid database bytes").unwrap();
    let wal = db.join("codeagent.sqlite-wal");
    fs::write(&wal, b"original WAL bytes").unwrap();

    let (addr, close, server) = start(data).await;
    let maintenance_dir = db.join("maintenance");
    let copy = fs::read_dir(&maintenance_dir)
        .unwrap()
        .next()
        .unwrap()
        .unwrap()
        .path();
    let copy_bytes = fs::read(&copy).unwrap();
    assert!(
        request_with_token(addr, "GET", LIST, Some(old.expose_secret()), "")
            .await
            .starts_with("HTTP/1.1 401")
    );
    let page = json_body(&request(addr, "GET", LIST, "").await);
    let item = &page["notifications"][0];
    assert_eq!(item["category"], "maintenance");
    assert_eq!(item["state"], "pending");
    assert!(item["session_id"].is_null());
    assert!(page["next_after"].is_null());
    let path = format!(
        "{LIST}/{}/acknowledge",
        item["notification_id"].as_str().unwrap()
    );
    let command = json!({"event_id":item["event_id"],"resource_version":item["resource_version"],
        "request_id":"maint-req","idempotency_key":"maint-key"});
    assert!(
        request_with_token(addr, "POST", &path, None, &command.to_string())
            .await
            .starts_with("HTTP/1.1 401")
    );
    assert!(
        request_with_token(
            addr,
            "POST",
            &path,
            Some(old.expose_secret()),
            &command.to_string()
        )
        .await
        .starts_with("HTTP/1.1 401")
    );
    let browser = format!("Authorization: Bearer {TOKEN}\r\nOrigin: http://{addr}\r\n");
    assert!(
        request_with_headers(addr, "POST", &path, &browser, &command.to_string())
            .await
            .starts_with("HTTP/1.1 403")
    );
    let browser = format!("Authorization: Bearer {TOKEN}\r\nSec-Fetch-Site: same-origin\r\n");
    assert!(
        request_with_headers(addr, "POST", &path, &browser, &command.to_string())
            .await
            .starts_with("HTTP/1.1 403")
    );
    let mut stale = command.clone();
    stale["resource_version"] = json!(1);
    assert!(
        request(addr, "POST", &path, &stale.to_string())
            .await
            .starts_with("HTTP/1.1 409")
    );
    assert!(
        request(
            addr,
            "POST",
            "/api/v1/notifications/ordinary-db-notice/acknowledge",
            &command.to_string()
        )
        .await
        .starts_with("HTTP/1.1 404")
    );
    let body = command.to_string();
    let (response, concurrent) = tokio::join!(
        request(addr, "POST", &path, &body),
        request(addr, "POST", &path, &body)
    );
    let receipt = json_body(&response);
    assert_eq!(json_body(&concurrent), receipt);
    assert_eq!(receipt["state"], "acknowledged");
    assert_eq!(receipt["event_id"], item["event_id"]);
    assert_eq!(
        json_body(&request(addr, "POST", &path, &command.to_string()).await),
        receipt
    );
    assert_eq!(
        json_body(&request(addr, "GET", LIST, "").await)["notifications"],
        json!([])
    );
    assert!(
        request(addr, "POST", "/api/v1/sessions", "{}")
            .await
            .starts_with("HTTP/1.1 503")
    );
    stop(close, server).await;
    let (addr, close, server) = start(data).await;
    assert_eq!(
        json_body(&request(addr, "POST", &path, &command.to_string()).await),
        receipt
    );
    assert_eq!(
        json_body(&request(addr, "GET", LIST, "").await)["notifications"],
        json!([])
    );
    stop(close, server).await;
    assert_eq!(fs::read(damaged).unwrap(), b"invalid database bytes");
    assert_eq!(fs::read(wal).unwrap(), b"original WAL bytes");
    assert_eq!(
        fs::read(backup_dir.join("database.sqlite")).unwrap(),
        original_image
    );
    assert_eq!(fs::read(copy).unwrap(), copy_bytes);
}

#[tokio::test]
async fn an_invalid_maintenance_ledger_keeps_read_only_diagnostics_available() {
    let tmp = tempfile::tempdir().unwrap();
    let data = tmp.path();
    inconsistent_primary(data);
    let ledger = data.join("maintenance-notices.json");
    fs::create_dir(&ledger).unwrap();
    let (addr, close, server) = start(data).await;
    assert_eq!(
        json_body(&request(addr, "GET", "/api/v1/status", "").await)["status"],
        "maintenance"
    );
    assert!(
        request(addr, "GET", "/api/v1/recovery", "")
            .await
            .starts_with("HTTP/1.1 200")
    );
    assert!(
        request(addr, "GET", LIST, "")
            .await
            .starts_with("HTTP/1.1 503")
    );
    let command =
        r#"{"event_id":"stale","resource_version":0,"request_id":"req","idempotency_key":"key"}"#;
    assert!(
        request(
            addr,
            "POST",
            "/api/v1/notifications/stale/acknowledge",
            command
        )
        .await
        .starts_with("HTTP/1.1 503")
    );
    stop(close, server).await;
    assert!(ledger.is_dir());
}

#[tokio::test]
async fn failed_healthy_startup_preserves_the_active_maintenance_generation() {
    let tmp = tempfile::tempdir().unwrap();
    let data = tmp.path();
    let database = inconsistent_primary(data);
    let (addr, close, server) = start(data).await;
    let page = json_body(&request(addr, "GET", LIST, "").await);
    let item = &page["notifications"][0];
    let path = format!(
        "{LIST}/{}/acknowledge",
        item["notification_id"].as_str().unwrap()
    );
    let command = json!({"event_id":item["event_id"],"resource_version":item["resource_version"],
        "request_id":"maintenance-before-attempt","idempotency_key":"maintenance-before-attempt"})
    .to_string();
    let receipt = json_body(&request(addr, "POST", &path, &command).await);
    stop(close, server).await;
    let ledger_path = data.join("maintenance-notices.json");
    let original_ledger = fs::read(&ledger_path).unwrap();

    // 临时恢复可读性，并将故障注入到通过装配检查后的 Profile 提交位置。
    let raw = rusqlite::Connection::open(&database).unwrap();
    raw.execute_batch(
        "DELETE FROM snapshots WHERE snapshot_id='bad';
        CREATE TRIGGER fail_profile_commit BEFORE INSERT ON service_profile_revisions
        BEGIN SELECT RAISE(ABORT, 'test startup profile commit failure'); END;",
    )
    .unwrap();
    drop(raw);
    let failure = LocalService::open(data, "127.0.0.1:0".parse().unwrap(), TOKEN)
        .await
        .err()
        .unwrap();
    assert!(
        failure
            .to_string()
            .contains("test startup profile commit failure"),
        "{failure}"
    );
    assert_eq!(
        StatusFile::new(data).read().unwrap().unwrap().reason_code,
        ReasonCode::StorageUnavailable
    );
    assert_eq!(fs::read(&ledger_path).unwrap(), original_ledger);

    let store = SqliteStore::open(database).unwrap();
    inconsistent_snapshot(&store);
    drop(store);
    let (addr, close, server) = start(data).await;
    assert_eq!(
        json_body(&request(addr, "GET", LIST, "").await)["notifications"],
        json!([])
    );
    assert_eq!(
        json_body(&request(addr, "POST", &path, &command).await),
        receipt
    );
    stop(close, server).await;
}

fn inconsistent_primary(data: &std::path::Path) -> std::path::PathBuf {
    let database = data.join("db/codeagent.sqlite");
    fs::create_dir_all(database.parent().unwrap()).unwrap();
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
    store.create_session("s", "w", "p", NOW, NOW).unwrap();
    inconsistent_snapshot(&store);
    database
}

fn inconsistent_snapshot(store: &SqliteStore) {
    store
        .save_snapshot("bad", "s", 0, "{}", "digest", "future", NOW)
        .unwrap();
}

type Running = tokio::task::JoinHandle<std::io::Result<()>>;

async fn start(data: &std::path::Path) -> (SocketAddr, oneshot::Sender<()>, Running) {
    let service = LocalService::open(data, "127.0.0.1:0".parse().unwrap(), TOKEN)
        .await
        .unwrap();
    let address = service.local_addr().unwrap();
    let (close, stopped) = oneshot::channel();
    let task = tokio::spawn(service.serve_until(async {
        let _ = stopped.await;
    }));
    (address, close, task)
}

async fn stop(close: oneshot::Sender<()>, task: Running) {
    close.send(()).unwrap();
    timeout(Duration::from_secs(5), task)
        .await
        .unwrap()
        .unwrap()
        .unwrap();
}
