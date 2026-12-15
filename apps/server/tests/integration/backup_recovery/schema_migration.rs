//! 使用生产启动和回环 HTTP 入口，验证迁移失败与暂时写锁的恢复行为。

use super::*;
use codeagent_plugin_session_management::storage::{BackupManifest, SnapshotTrigger};
use rusqlite::Connection;
use std::{path::Path, time::Instant};

#[ignore = "V1 持久 Turn 引擎已由 9fb1d720 下线，夹具等待迁移到 V2 入口"]
#[tokio::test]
async fn invalid_migration_history_uses_latest_verified_backup_in_read_only_http_maintenance() {
    let temp = tempfile::tempdir().unwrap();
    let data = temp.path();
    let database = data.join("db/codeagent.sqlite");
    prepare_database(&database);

    let old = publish_backup(data, "2026-11-19", "old");
    let chosen = publish_backup(data, "2026-11-20", "chosen");
    let newer = publish_backup(data, "2026-11-21", "newest-invalid");
    assert!(old.completed_at_unix_seconds <= chosen.completed_at_unix_seconds);
    assert!(chosen.completed_at_unix_seconds <= newer.completed_at_unix_seconds);
    let chosen_image = data.join("backups/daily-2026-11-20/database.sqlite");
    let chosen_bytes = fs::read(&chosen_image).unwrap();
    let newer_image = data.join("backups/daily-2026-11-21/database.sqlite");
    let mut newer_bytes = fs::read(&newer_image).unwrap();
    newer_bytes[0] ^= 1;
    fs::write(&newer_image, &newer_bytes).unwrap();

    // 损坏版本摘要而非数据库头。提交留在 WAL，模拟升级前崩溃后留下的证据。
    let current = Connection::open(&database).unwrap();
    current
        .execute_batch(
            "PRAGMA wal_autocheckpoint=0;
             UPDATE _sqlx_migrations SET checksum=zeroblob(48) WHERE version=1;",
        )
        .unwrap();
    let primary = fs::read(&database).unwrap();
    let wal = data.join("db/codeagent.sqlite-wal");
    let original_wal = fs::read(&wal).unwrap();
    assert!(!original_wal.is_empty());

    let service = open(data).await.unwrap();
    let status_file = StatusFile::new(data).read().unwrap().unwrap();
    assert_eq!(
        status_file.reason_code,
        ReasonCode::RecoveryRequiresAttention
    );
    let (addr, stop, task) = serve(service);
    let status = json_body(&request(addr, "GET", "/api/v1/status", "").await);
    assert_eq!(status["status"], "maintenance");
    assert_eq!(
        status["last_successful_full_backup_unix_seconds"],
        chosen.completed_at_unix_seconds
    );
    let recovery = json_body(&request(addr, "GET", "/api/v1/recovery", "").await);
    assert_eq!(recovery["state"], "RecoveryError");
    assert_eq!(recovery["sessions_checked"], 1);
    let path = "/api/v1/sessions/chosen/snapshot";
    let snapshot = json_body(&request(addr, "GET", path, "").await);
    assert!(snapshot.to_string().contains("snapshot-chosen"));
    for unavailable in ["old", "newest-invalid", "live-only"] {
        let path = format!("/api/v1/sessions/{unavailable}/snapshot");
        let response = request(addr, "GET", &path, "").await;
        assert!(response.starts_with("HTTP/1.1 404"), "{response}");
    }
    let response = request(
        addr,
        "POST",
        "/api/v1/sessions",
        r#"{"session_id":"must-not-be-written"}"#,
    )
    .await;
    assert!(response.starts_with("HTTP/1.1 503"), "{response}");
    stop_service(stop, task).await;

    let maintenance_copy = data.join(format!("db/maintenance/{}.sqlite", chosen.sha256));
    assert_eq!(fs::read(maintenance_copy).unwrap(), chosen_bytes);
    assert_eq!(fs::read(chosen_image).unwrap(), chosen_bytes);
    assert_eq!(fs::read(newer_image).unwrap(), newer_bytes);
    assert_eq!(fs::read(database).unwrap(), primary);
    assert_eq!(fs::read(wal).unwrap(), original_wal);
    drop(current);
}

#[ignore = "V1 持久 Turn 引擎已由 9fb1d720 下线，夹具等待迁移到 V2 入口"]
#[tokio::test]
async fn failed_pending_migration_recovers_the_verified_pre_migration_image() {
    let temp = tempfile::tempdir().unwrap();
    let data = temp.path();
    let database = data.join("db/codeagent.sqlite");
    prepare_database(&database);
    let current = Connection::open(&database).unwrap();
    // 第 13 条迁移会先写索引，第 14 条脚本登记时失败，验证整批回滚和恢复镜像边界。
    current
        .execute_batch(
            "PRAGMA wal_autocheckpoint=0;
             DELETE FROM _sqlx_migrations WHERE version IN (13,14);
             DELETE FROM schema_migrations WHERE version IN ('013','014');
             DROP INDEX idx_sessions_workspace_state;
             CREATE TRIGGER reject_pending_migration BEFORE INSERT ON _sqlx_migrations
             WHEN NEW.version=14 BEGIN SELECT RAISE(ABORT, 'test migration registration failure'); END;",
        )
        .unwrap();
    let primary_bytes = fs::read(&database).unwrap();
    let wal_path = data.join("db/codeagent.sqlite-wal");
    let wal_bytes = fs::read(&wal_path).unwrap();

    let (addr, stop, task) = serve(open(data).await.unwrap());
    let status = json_body(&request(addr, "GET", "/api/v1/status", "").await);
    assert_eq!(status["status"], "maintenance");
    let recovery = json_body(&request(addr, "GET", "/api/v1/recovery", "").await);
    assert_eq!(recovery["state"], "RecoveryError");
    let path = "/api/v1/sessions/live-only/snapshot";
    let snapshot = json_body(&request(addr, "GET", path, "").await);
    assert!(snapshot.to_string().contains("snapshot-live-only"));
    stop_service(stop, task).await;

    let mut bundles = fs::read_dir(data.join("backups")).unwrap();
    let bundle = bundles.next().unwrap().unwrap().path();
    assert!(
        bundle
            .file_name()
            .unwrap()
            .to_str()
            .unwrap()
            .starts_with("migration-")
    );
    assert!(bundles.next().is_none());
    let manifest = BackupManifest::read_json(bundle.join("manifest.json")).unwrap();
    assert_eq!(
        status["last_successful_full_backup_unix_seconds"],
        manifest.completed_at_unix_seconds
    );
    assert_eq!(
        fs::read(bundle.join("before-migration.sqlite")).unwrap(),
        primary_bytes
    );
    assert_eq!(
        fs::read(bundle.join("before-migration.sqlite-wal")).unwrap(),
        wal_bytes
    );
    let copy = data.join(format!("db/maintenance/{}.sqlite", manifest.sha256));
    assert_eq!(
        fs::read(&copy).unwrap(),
        fs::read(bundle.join("database.sqlite")).unwrap()
    );
    let recovered =
        Connection::open_with_flags(copy, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY).unwrap();
    for db in [&current, &recovered] {
        let pending_steps_applied: i64 = db
            .query_row(
                "SELECT (SELECT count(*) FROM _sqlx_migrations WHERE version IN (13,14))
                   + (SELECT count(*) FROM sqlite_schema WHERE name='idx_sessions_workspace_state')",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(pending_steps_applied, 0);
    }
    assert_eq!(fs::read(database).unwrap(), primary_bytes);
    assert_eq!(fs::read(wal_path).unwrap(), wal_bytes);
}

#[ignore = "V1 持久 Turn 引擎已由 9fb1d720 下线，夹具等待迁移到 V2 入口"]
#[tokio::test]
async fn exhausted_sqlite_startup_write_lock_skips_fallback_and_allows_restart_after_release() {
    let temp = tempfile::tempdir().unwrap();
    let data = temp.path();
    let database = data.join("db/codeagent.sqlite");
    prepare_database(&database);
    publish_backup(data, "2026-11-22", "fallback-only");

    let writer = Connection::open(&database).unwrap();
    writer
        .execute_batch(
            "BEGIN IMMEDIATE;
             UPDATE sessions SET retention_until='2032-01-01T00:00:00Z' WHERE session_id='live-only';",
        )
        .unwrap();
    let started = Instant::now();
    let failure = match timeout(Duration::from_secs(20), open(data)).await.unwrap() {
        Ok(_) => panic!("写锁未释放时服务不能就绪或使用旧备份"),
        Err(failure) => failure,
    };
    assert!(
        failure.to_string().contains("database is locked"),
        "{failure}"
    );
    // 允许不同 SQLite 平台的计时误差，确认确实等待了生产 busy_timeout。
    assert!(started.elapsed() >= Duration::from_secs(4));
    let status = StatusFile::new(data).read().unwrap().unwrap();
    assert_eq!(status.state, ServiceState::StartupFailed);
    assert_eq!(status.reason_code, ReasonCode::StorageUnavailable);
    assert!(!data.join("db/maintenance").exists());

    writer.execute_batch("ROLLBACK").unwrap();
    drop(writer);
    let service = open(data).await.unwrap();
    let status = StatusFile::new(data).read().unwrap().unwrap();
    assert_eq!(status.state, ServiceState::Ready);
    let (addr, stop, task) = serve(service);
    let status = json_body(&request(addr, "GET", "/api/v1/status", "").await);
    assert_eq!(status["status"], "ready");
    let path = "/api/v1/sessions/live-only/snapshot";
    let snapshot = json_body(&request(addr, "GET", path, "").await);
    assert!(snapshot.to_string().contains("snapshot-live-only"));
    let path = "/api/v1/sessions/fallback-only/snapshot";
    let response = request(addr, "GET", path, "").await;
    assert!(response.starts_with("HTTP/1.1 404"), "{response}");
    let response = request(
        addr,
        "POST",
        "/api/v1/sessions",
        r#"{"session_id":"after-lock-release","workspace_id":"w","title":"SQLite recovery drill","config_profile":"default","request_id":"write-after-release","idempotency_key":"write-after-release"}"#,
    )
    .await;
    assert!(response.starts_with("HTTP/1.1 201"), "{response}");
    stop_service(stop, task).await;

    let read = Connection::open(&database).unwrap();
    let (retention, created): (String, bool) = read
        .query_row(
            "SELECT retention_until, EXISTS(SELECT 1 FROM sessions WHERE session_id='after-lock-release')
             FROM sessions WHERE session_id='live-only'",
            [],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .unwrap();
    assert_eq!(retention, "2027-02-20T00:00:00Z");
    assert!(created);
}

fn prepare_database(database: &Path) {
    fs::create_dir_all(database.parent().unwrap()).unwrap();
    let store = SqliteStore::open(database).unwrap();
    seed_session(&store, "live-only");
}

fn publish_backup(data: &Path, day: &str, session: &str) -> BackupManifest {
    let bundle = data.join("backups").join(format!("daily-{day}"));
    fs::create_dir_all(&bundle).unwrap();
    let store = SqliteStore::open_in_memory().unwrap();
    seed_session(&store, session);
    let manifest = store.create_backup(bundle.join("database.sqlite")).unwrap();
    manifest.write_json(bundle.join("manifest.json")).unwrap();
    manifest
}

fn seed_session(store: &SqliteStore, session: &str) {
    store
        .create_workspace("w", "local-user", ".", "policy", NOW)
        .unwrap();
    store
        .create_session(session, "w", "profile", "2027-02-20T00:00:00Z", NOW)
        .unwrap();
    store
        .capture_snapshot(
            session,
            &format!("snapshot-{session}"),
            "v1",
            SnapshotTrigger::Backup,
            NOW,
        )
        .unwrap()
        .unwrap();
}

async fn open(data: &Path) -> std::io::Result<LocalService> {
    LocalService::open(data, "127.0.0.1:0".parse().unwrap(), TOKEN).await
}

type Running = tokio::task::JoinHandle<std::io::Result<()>>;

fn serve(service: LocalService) -> (SocketAddr, oneshot::Sender<()>, Running) {
    let addr = service.local_addr().unwrap();
    let (stop, stopping) = oneshot::channel();
    let task = tokio::spawn(service.serve_until(async {
        let _ = stopping.await;
    }));
    (addr, stop, task)
}

async fn stop_service(stop: oneshot::Sender<()>, task: Running) {
    stop.send(()).unwrap();
    timeout(Duration::from_secs(5), task)
        .await
        .unwrap()
        .unwrap()
        .unwrap();
}
