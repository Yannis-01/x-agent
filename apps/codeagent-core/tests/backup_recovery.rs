//! 验证真实服务能在主库损坏时用日备份提供只读维护诊断。

use codeagent_plugin_session_management::storage::SqliteStore;
use core_bootstrap::{
    LocalService, ReasonCode, ServiceState, StatusFile, device_credentials::TokenScope,
};
use serde_json::Value;
use std::{fs, net::SocketAddr, time::Duration};
use tokio::{sync::oneshot, time::timeout};

#[path = "backup_recovery/abrupt.rs"]
mod abrupt;
#[path = "backup_recovery/business_write_lock.rs"]
mod business_write_lock;
#[path = "backup_recovery/continuous.rs"]
mod continuous;
#[path = "backup_recovery/deletion_fence.rs"]
mod deletion_fence;
#[path = "backup_recovery/maintenance_notice.rs"]
mod maintenance_notice;
#[path = "backup_recovery/manual.rs"]
mod manual;
#[path = "backup_recovery/missing_wal.rs"]
mod missing_wal;
#[path = "backup_recovery/otlp_fixture.rs"]
mod otlp_fixture;
#[path = "backup_recovery/schema_migration.rs"]
mod schema_migration;
#[path = "backup_recovery/session_recovery_legacy.rs"]
mod session_recovery_legacy;
#[path = "backup_recovery/snapshot_metrics.rs"]
mod snapshot_metrics;
#[path = "support/recovery_http.rs"]
mod test_http;
#[path = "backup_recovery/write_metrics.rs"]
mod write_metrics;

use test_http::{
    TOKEN, json_body, request, request_with_deadline, request_with_headers, request_with_token,
};

const NOW: &str = "2026-11-22T00:00:00Z";

#[tokio::test]
async fn damaged_primary_and_legacy_archive_leave_the_full_image_recoverable() {
    let temp = tempfile::tempdir().unwrap();
    let data = temp.path();
    let directory = data.join("backups/daily-2026-11-22");
    fs::create_dir_all(&directory).unwrap();
    let store = SqliteStore::open_in_memory().unwrap();
    store
        .create_workspace(
            "w",
            "u",
            "../../crates/core/runtime/bootstrap",
            "policy",
            NOW,
        )
        .unwrap();
    store
        .create_session("rescue", "w", "c", "2027-02-20T00:00:00Z", NOW)
        .unwrap();
    store
        .save_snapshot("saved-snapshot", "rescue", 0, "{}", "digest", "v1", NOW)
        .unwrap();
    let manifest = store
        .create_backup(directory.join("database.sqlite"))
        .unwrap();
    manifest
        .write_json(directory.join("manifest.json"))
        .unwrap();
    // 旧版归档不是全量镜像的恢复依赖，即使附件损坏也应恢复最新镜像。
    fs::write(directory.join("wal.archive"), "truncated legacy WAL").unwrap();
    fs::write(directory.join("wal-manifest.json"), "invalid JSON").unwrap();

    let db = data.join("db");
    fs::create_dir(&db).unwrap();
    let original = [
        ("codeagent.sqlite", "invalid database bytes"),
        ("codeagent.sqlite-wal", "preserve invalid WAL bytes"),
        ("codeagent.sqlite-shm", "preserve original SHM"),
    ];
    for (name, bytes) in original {
        fs::write(db.join(name), bytes).unwrap();
    }
    let server = LocalService::open(data, "127.0.0.1:0".parse().unwrap(), TOKEN)
        .await
        .unwrap();
    let state = StatusFile::new(data).read().unwrap().unwrap();
    assert_eq!(state.state, ServiceState::Maintenance);
    assert_eq!(state.reason_code, ReasonCode::RecoveryRequiresAttention);
    let addr = server.local_addr().unwrap();
    let (stop, stopping) = oneshot::channel();
    let task = tokio::spawn(server.serve_until(async {
        let _ = stopping.await;
    }));
    let diagnostics = request(addr, "GET", "/api/v1/recovery", "").await;
    assert!(diagnostics.starts_with("HTTP/1.1 200"));
    assert!(diagnostics.contains("RecoveryError"));
    let status = json_body(&request(addr, "GET", "/api/v1/status", "").await);
    assert_eq!(
        status["last_successful_full_backup_unix_seconds"],
        manifest.completed_at_unix_seconds
    );
    assert!(status.get("backup_retention_days").is_none());
    let timing = status["last_backup_recovery"].clone();
    assert_eq!(timing["reached"], "read_only_maintenance");
    assert!(timing["duration_millis"].is_u64());
    assert!(timing["completed_at_unix_seconds"].is_u64());
    let report = json_body(&request(addr, "GET", "/api/v1/sessions/rescue/backup", "").await);
    assert_eq!(report["recoverable_cursor"], "rescue:0");
    assert!(report["current_cursor"].is_null());
    assert_eq!(report["possible_event_loss_window"], Value::Null);
    let snapshot = request(addr, "GET", "/api/v1/sessions/rescue/snapshot", "").await;
    assert!(snapshot.starts_with("HTTP/1.1 200"));
    assert!(snapshot.contains("saved-snapshot"));
    let prohibited = request(
        addr,
        "POST",
        "/api/v1/sessions",
        r#"{"session_id":"blocked"}"#,
    )
    .await;
    assert!(prohibited.starts_with("HTTP/1.1 503"));
    stop.send(()).unwrap();
    timeout(Duration::from_secs(5), task)
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    assert_eq!(fs::read_dir(db.join("maintenance")).unwrap().count(), 1);
    for (name, bytes) in original {
        assert_eq!(fs::read_to_string(db.join(name)).unwrap(), bytes);
        fs::remove_file(db.join(name)).unwrap();
    }
    // 模拟操作者恢复可写主库。健康启动应展示已落盘的只读恢复记录，而非重新计时。
    fs::copy(
        directory.join("database.sqlite"),
        db.join("codeagent.sqlite"),
    )
    .unwrap();
    let mut profile = codeagent_plugin_configuration_and_feature_flags::Profile::default();
    profile.backup.retention_days = 18;
    let server =
        LocalService::open_with_profile(data, "127.0.0.1:0".parse().unwrap(), TOKEN, &profile)
            .await
            .unwrap();
    let addr = server.local_addr().unwrap();
    let (stop, stopping) = oneshot::channel();
    let task = tokio::spawn(server.serve_until(async {
        let _ = stopping.await;
    }));
    let status = json_body(&request(addr, "GET", "/api/v1/status", "").await);
    assert_eq!(status["status"], "ready");
    assert_eq!(status["backup_retention_days"], 18);
    assert_eq!(status["last_backup_recovery"], timing);
    stop.send(()).unwrap();
    timeout(Duration::from_secs(5), task)
        .await
        .unwrap()
        .unwrap()
        .unwrap();
}

#[tokio::test]
async fn backup_status_uses_a_verified_image_and_scopes_cursors_to_owned_sessions() {
    let temp = tempfile::tempdir().unwrap();
    let data = temp.path();
    fs::create_dir(data.join("db")).unwrap();
    let store = SqliteStore::open(data.join("db/codeagent.sqlite")).unwrap();
    for (workspace, owner, session) in [
        ("w", "local-user", "visible"),
        ("other-w", "other-owner", "private-session"),
    ] {
        store
            .create_workspace(
                workspace,
                owner,
                "../../crates/core/runtime/bootstrap",
                "policy",
                NOW,
            )
            .unwrap();
        store
            .create_session(session, workspace, "c", "2027-02-20T00:00:00Z", NOW)
            .unwrap();
        store
            .append_event(
                session,
                session,
                None,
                "message.saved",
                1,
                Some("{}"),
                "digest",
                None,
                NOW,
            )
            .unwrap();
        store
            .capture_snapshot(
                session,
                session,
                "v1",
                codeagent_plugin_session_management::storage::SnapshotTrigger::Backup,
                NOW,
            )
            .unwrap();
    }
    let older = data.join("backups/daily-2000-01-01");
    fs::create_dir_all(&older).unwrap();
    let manifest = store.create_backup(older.join("database.sqlite")).unwrap();
    manifest.write_json(older.join("manifest.json")).unwrap();
    store
        .append_event(
            "new",
            "visible",
            None,
            "message.saved",
            1,
            Some("{}"),
            "digest",
            None,
            NOW,
        )
        .unwrap();
    store
        .create_session("unprotected", "w", "c", "2027-02-20T00:00:00Z", NOW)
        .unwrap();
    let window = store.local_backup_window("03:00", 30, None).unwrap();
    let broken = data
        .join("backups")
        .join(format!("daily-{}", window.latest_due_date));
    fs::create_dir(&broken).unwrap();
    let broken_manifest = store.create_backup(broken.join("database.sqlite")).unwrap();
    broken_manifest
        .write_json(broken.join("manifest.json"))
        .unwrap();
    let mut bytes = fs::read(broken.join("database.sqlite")).unwrap();
    bytes[0] ^= 1;
    fs::write(broken.join("database.sqlite"), bytes).unwrap();
    // 本用例核对已验证全量镜像与未归档事件的缺口；主动阻止首个连续基线将缺口覆盖。
    let blocked_generation = data.join("backups/continuous-wal-v1");
    fs::write(&blocked_generation, b"fixture blocks continuous capture").unwrap();
    drop(store);

    let service = LocalService::open(data, "127.0.0.1:0".parse().unwrap(), TOKEN)
        .await
        .unwrap();
    let manager = service.device_credentials().unwrap();
    manager
        .register_device("backup-reader", "local-user", "keychain://reader")
        .unwrap();
    let reader = manager
        .issue_token(
            "backup-reader",
            &[TokenScope::Read],
            Duration::from_secs(60),
        )
        .unwrap();
    let token = Some(reader.expose_secret());
    let addr = service.local_addr().unwrap();
    let (stop, stopping) = oneshot::channel();
    let task = tokio::spawn(service.serve_until(async {
        let _ = stopping.await;
    }));

    for path in ["/api/v1/status", "/api/v1/sessions/visible/backup"] {
        assert!(
            request_with_token(addr, "GET", path, None, "")
                .await
                .starts_with("HTTP/1.1 401")
        );
    }
    let status = timeout(Duration::from_secs(5), async {
        loop {
            let report =
                json_body(&request_with_token(addr, "GET", "/api/v1/status", token, "").await);
            if report["last_successful_full_backup_unix_seconds"].is_u64() {
                break report;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();
    assert_eq!(
        status["last_successful_full_backup_unix_seconds"],
        manifest.completed_at_unix_seconds
    );
    assert!(!status.to_string().contains("private-session"));
    assert_eq!(status["backup_retention_days"], 30);
    assert!(status.get("last_backup_recovery").is_none());

    let report = json_body(
        &request_with_token(addr, "GET", "/api/v1/sessions/visible/backup", token, "").await,
    );
    assert_eq!(report["recoverable_cursor"], "visible:1");
    assert_eq!(report["current_cursor"], "visible:2");
    assert_eq!(
        report["possible_event_loss_window"],
        serde_json::json!({"earliest_unix_millis": 1795305600000_u64, "latest_unix_millis": 1795305600000_u64})
    );
    let report = json_body(
        &request_with_token(
            addr,
            "GET",
            "/api/v1/sessions/unprotected/backup",
            token,
            "",
        )
        .await,
    );
    assert_eq!(report["recoverable_cursor"], Value::Null);
    assert_eq!(report["current_cursor"], "unprotected:0");
    assert_eq!(report["possible_event_loss_window"], Value::Null);
    for session in ["private-session", "unknown"] {
        let path = format!("/api/v1/sessions/{session}/backup");
        assert!(
            request_with_token(addr, "GET", &path, token, "")
                .await
                .starts_with("HTTP/1.1 404")
        );
    }
    // 恢复正常目录创建能力，让停机按生产流程封存 WAL。
    fs::remove_file(blocked_generation).unwrap();
    stop.send(()).unwrap();
    timeout(Duration::from_secs(5), task)
        .await
        .unwrap()
        .unwrap()
        .unwrap();
}
