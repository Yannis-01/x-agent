//! 真实回环传输发现回放异常后持久隔离该 Session。

use super::*;
use codeagent_plugin_session_management::storage::{
    MessageTurnAdmission, SqliteStore, TurnVersion,
};
use futures_util::StreamExt;
use rusqlite::Connection;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::path::Path;
use std::process::{Command, Output};
use tokio::task::JoinHandle;
use tokio_tungstenite::{
    connect_async,
    tungstenite::{Message, client::IntoClientRequest},
};

const NOW: &str = "2026-11-22T00:00:00Z";
const RETENTION: &str = "2027-02-20T00:00:00Z";

#[path = "session_recovery/cursor_repair.rs"]
mod cursor_repair;
#[path = "session_recovery/report.rs"]
mod report;

#[ignore = "V1 持久 Turn 引擎已由 9fb1d720 下线，夹具等待迁移到 V2 入口"]
#[tokio::test]
async fn session_recovery_http_replay_blocks_only_the_affected_session() {
    let directory = fixture();
    let service = Running::start(directory.path()).await;
    corrupt(directory.path(), "alpha", "event_version = 2");
    let response = get(service.addr, "/api/v1/sessions/alpha/events", &auth()).await;
    assert!(response.starts_with("HTTP/1.1 409"), "{response}");
    assert!(!response.contains("diagnostic-fixture"));
    assert_quarantined(service.addr, "event_version_incompatible").await;
    assert_healthy_peer(service.addr).await;
    service.shutdown().await;
}

#[tokio::test]
async fn session_recovery_preserves_verified_backup_but_hides_the_isolated_primary_position() {
    let data = fixture();
    let store = SqliteStore::open(data.path().join("db/codeagent.sqlite")).unwrap();
    let backups = data.path().join("backups");
    let due = store
        .local_backup_window("03:00", 30, None)
        .unwrap()
        .latest_due_date;
    let full = backups.join(format!("daily-{due}"));
    std::fs::create_dir_all(&full).unwrap();
    let manifest = store.create_backup(full.join("database.sqlite")).unwrap();
    manifest.write_json(full.join("manifest.json")).unwrap();
    // 固定单次备份位置，确保后续写入受测时仍未被连续归档覆盖。
    let blocked_wal = backups.join("continuous-wal-v1");
    std::fs::write(&blocked_wal, b"fixture blocks continuous WAL").unwrap();
    let digest = format!("{:x}", Sha256::digest(b"{}"));
    for session in ["alpha", "beta"] {
        store
            .append_event(
                &format!("later-{session}"),
                session,
                None,
                "FixtureEvent",
                1,
                Some("{}"),
                &digest,
                None,
                NOW,
            )
            .unwrap();
    }
    drop(store);
    let service = Running::start(data.path()).await;
    let before = timeout(Duration::from_secs(5), async {
        loop {
            let backup = session_backup(service.addr, "alpha").await;
            if backup["recoverable_cursor"] == "alpha:1" {
                break backup;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .unwrap();
    assert_eq!(before["current_cursor"], "alpha:2");
    assert!(before["possible_event_loss_window"].is_object());
    let peer_before = session_backup(service.addr, "beta").await;
    assert_eq!(peer_before["recoverable_cursor"], "beta:1");
    assert_eq!(peer_before["current_cursor"], "beta:2");
    assert!(peer_before["possible_event_loss_window"].is_object());

    corrupt(data.path(), "alpha", "event_version = 2");
    let response = get(service.addr, "/api/v1/sessions/alpha/events", &auth()).await;
    assert!(response.starts_with("HTTP/1.1 409"), "{response}");
    let isolated = session_backup(service.addr, "alpha").await;
    assert_eq!(isolated["recoverable_cursor"], before["recoverable_cursor"]);
    assert_eq!(
        isolated["last_successful_full_backup_unix_seconds"],
        manifest.completed_at_unix_seconds
    );
    assert_eq!(isolated["current_cursor"], Value::Null);
    assert_eq!(isolated["possible_event_loss_window"], Value::Null);
    assert_eq!(session_backup(service.addr, "beta").await, peer_before);

    std::fs::remove_file(blocked_wal).unwrap();
    service.shutdown().await;
}

async fn session_backup(addr: SocketAddr, session: &str) -> Value {
    let response = get(addr, &format!("/api/v1/sessions/{session}/backup"), &auth()).await;
    assert!(response.starts_with("HTTP/1.1 200"), "{response}");
    serde_json::from_str(response.split_once("\r\n\r\n").unwrap().1).unwrap()
}

#[ignore = "V1 持久 Turn 引擎已由 9fb1d720 下线，夹具等待迁移到 V2 入口"]
#[tokio::test]
async fn session_recovery_ignores_bad_client_cursor_but_detects_missing_committed_tail() {
    let directory = fixture();
    let service = Running::start(directory.path()).await;
    let db = directory.path().join("db/codeagent.sqlite");
    let connection = Connection::open(&db).unwrap();
    connection
        .execute(
            "DELETE FROM events WHERE session_id='alpha' AND sequence=1",
            [],
        )
        .unwrap();
    assert!(
        get(service.addr, "/api/v1/sessions/alpha/events", "")
            .await
            .starts_with("HTTP/1.1 401")
    );
    for invalid in ["beta:1", "alpha:2"] {
        let response = get(
            service.addr,
            &format!("/api/v1/sessions/alpha/events?cursor={invalid}"),
            &auth(),
        )
        .await;
        assert!(response.starts_with("HTTP/1.1 400"), "{response}");
    }
    assert!(recovery_status(service.addr).await.is_null());
    let response = get(
        service.addr,
        "/api/v1/sessions/alpha/events?cursor=alpha:1",
        &auth(),
    )
    .await;
    assert!(response.starts_with("HTTP/1.1 409"), "{response}");
    assert_quarantined(service.addr, "event_sequence_gap").await;
    assert_eq!(recovery_status(service.addr).await["sequence"], 1);
    service.shutdown().await;
}

#[tokio::test]
async fn retired_sse_snapshot_does_not_read_corrupted_session_state() {
    let directory = fixture();
    let service = Running::start(directory.path()).await;
    corrupt(directory.path(), "alpha", "payload_json = '{}' ");
    // 退役路径直接返回 404，不再通过业务快照或损坏的持久事件构造状态。
    for version in [1, 2] {
        for query in ["workspace=/work", "directory=/work", "session_id=alpha"] {
            let response = get(
                service.addr,
                &format!("/api/v{version}/event/snapshot?{query}"),
                &auth(),
            )
            .await;
            assert!(response.starts_with("HTTP/1.1 404"), "{response}");
        }
    }
    let response = get(service.addr, "/api/v1/sessions/alpha/events", &auth()).await;
    assert!(response.starts_with("HTTP/1.1 409"), "{response}");
    service.shutdown().await;
}

#[ignore = "V1 持久 Turn 引擎已由 9fb1d720 下线，夹具等待迁移到 V2 入口"]
#[tokio::test]
async fn session_recovery_websocket_checks_the_first_page_before_upgrading() {
    let directory = fixture();
    let service = Running::start(directory.path()).await;
    corrupt(directory.path(), "alpha", "event_version = 91");
    let mut handshake = format!("ws://{}/api/v1/sessions/alpha/events/ws", service.addr)
        .into_client_request()
        .unwrap();
    handshake
        .headers_mut()
        .insert("authorization", format!("Bearer {TOKEN}").parse().unwrap());
    let result = timeout(Duration::from_secs(5), connect_async(handshake))
        .await
        .unwrap();
    assert!(
        matches!(result, Err(tokio_tungstenite::tungstenite::Error::Http(ref response))
            if response.status() == 409),
        "{result:?}"
    );
    assert_quarantined(service.addr, "event_version_incompatible").await;
    service.shutdown().await;
}

#[ignore = "V1 持久 Turn 引擎已由 9fb1d720 下线，夹具等待迁移到 V2 入口"]
#[tokio::test]
async fn session_recovery_websocket_closes_existing_stream_before_leaking_a_bad_page() {
    let directory = fixture();
    let service = Running::start(directory.path()).await;
    let mut handshake = format!("ws://{}/api/v1/sessions/alpha/events/ws", service.addr)
        .into_client_request()
        .unwrap();
    handshake
        .headers_mut()
        .insert("authorization", format!("Bearer {TOKEN}").parse().unwrap());
    let (mut socket, _) = connect_async(handshake).await.unwrap();
    let first = timeout(Duration::from_secs(5), socket.next())
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    let Message::Text(first) = first else {
        panic!("expected first durable event")
    };
    let event: Value = serde_json::from_str(&first).unwrap();
    assert_eq!(event["event_id"], "event-alpha");
    let store = SqliteStore::open(directory.path().join("db/codeagent.sqlite")).unwrap();
    store
        .append_event(
            "bad-next",
            "alpha",
            None,
            "FixtureEvent",
            2,
            None,
            "legacy-digest",
            None,
            NOW,
        )
        .unwrap();
    let next = timeout(Duration::from_secs(5), socket.next())
        .await
        .unwrap();
    assert!(
        matches!(next, Some(Ok(Message::Close(_)) | Err(_)) | None),
        "{next:?}"
    );
    assert_quarantined(service.addr, "event_version_incompatible").await;
    drop(socket);
    service.shutdown().await;
}

#[tokio::test]
async fn session_recovery_does_not_hide_an_independent_snapshot_fault() {
    let directory = fixture();
    let store = SqliteStore::open(directory.path().join("db/codeagent.sqlite")).unwrap();
    store
        .save_snapshot(
            "bad-schema",
            "alpha",
            1,
            "{}",
            "legacy-digest",
            "foreign-schema",
            NOW,
        )
        .unwrap();
    corrupt(directory.path(), "alpha", "event_version = 2");
    let service = Running::start(directory.path()).await;
    let status = get(service.addr, "/api/v1/status", &auth()).await;
    assert!(status.contains(r#""status":"maintenance""#), "{status}");
    assert!(store.session_recovery("alpha").unwrap().is_none());
    service.shutdown().await;
}

#[ignore = "V1 持久 Turn 引擎已由 9fb1d720 下线，夹具等待迁移到 V2 入口"]
#[tokio::test]
async fn session_recovery_startup_quarantines_one_session_and_keeps_other_sessions_writable() {
    let directory = fixture();
    let store = SqliteStore::open(directory.path().join("db/codeagent.sqlite")).unwrap();
    for session in ["alpha", "beta"] {
        seed_queued(&store, session);
    }
    corrupt(directory.path(), "alpha", "event_version = 2");
    let service = Running::start(directory.path()).await;
    assert_eq!(
        store.load_turn("queued-alpha").unwrap().unwrap().state,
        "Admitted"
    );
    assert_eq!(
        store.load_turn("queued-beta").unwrap().unwrap().state,
        "Running"
    );
    assert_healthy_peer(service.addr).await;
    assert_quarantined(service.addr, "event_version_incompatible").await;
    service.shutdown().await;

    // 内容碰巧可读也不能替代受信任、带修订的复验确认。
    corrupt(directory.path(), "alpha", "event_version = 1");
    let restarted = Running::start(directory.path()).await;
    assert_quarantined(restarted.addr, "event_version_incompatible").await;
    restarted.shutdown().await;
}

fn seed_queued(store: &SqliteStore, session: &str) {
    let id = format!("queued-{session}");
    let branch_id = format!("branch-{session}");
    store
        .admit_local_turn(
            MessageTurnAdmission {
                turn_id: &id,
                session_id: session,
                branch_id: &branch_id,
                input_message_id: &id,
                config_snapshot_id: "config-default",
                plugin_versions_json: "{}",
                secret_reference_versions_json: "{}",
                budget_snapshot_json: "{}",
                queue_entry_id: &id,
                request_id: &id,
                idempotency_key: &id,
                input_reference: &id,
                role: "user",
                content_json: Some(r#""fixture""#),
                content_digest: "legacy-digest",
                now: NOW,
            },
            TurnVersion {
                state: "Admitted",
                version: 1,
            },
            "[]",
            None,
        )
        .unwrap();
}

#[ignore = "V1 持久 Turn 引擎已由 9fb1d720 下线，夹具等待迁移到 V2 入口"]
#[tokio::test]
async fn session_recovery_operator_requires_instance_lock_and_verifies_before_reopening() {
    let directory = fixture();
    corrupt(directory.path(), "alpha", "event_version = 2");
    let service = Running::start(directory.path()).await;
    let blocked = recovery_status(service.addr).await;
    let first_revision = blocked["revision"].as_i64().unwrap();
    let running = confirm(directory.path(), first_revision);
    assert!(!running.status.success());
    assert!(String::from_utf8_lossy(&running.stderr).contains("data directory is in use"));
    service.shutdown().await;

    let stale = confirm(directory.path(), first_revision + 1);
    assert!(!stale.status.success());
    assert!(String::from_utf8_lossy(&stale.stderr).contains("revision changed"));
    let not_repaired = confirm(directory.path(), first_revision);
    assert!(!not_repaired.status.success());
    assert!(String::from_utf8_lossy(&not_repaired.stderr).contains("verification failed"));

    let store = SqliteStore::open(directory.path().join("db/codeagent.sqlite")).unwrap();
    let still_blocked = store.session_recovery("alpha").unwrap().unwrap();
    assert_eq!(still_blocked.state, "RecoveryError");
    assert!(still_blocked.revision > first_revision);
    corrupt(directory.path(), "alpha", "event_version = 1");
    let repaired = confirm(directory.path(), still_blocked.revision);
    assert!(repaired.status.success(), "{repaired:?}");
    let receipt: Value = serde_json::from_slice(&repaired.stdout).unwrap();
    assert_eq!(receipt["state"], "Active");
    assert_eq!(
        confirm(directory.path(), still_blocked.revision).stdout,
        repaired.stdout
    );
    let recovered = store.read_events("alpha", 0, 10).unwrap();
    assert_eq!(
        recovered
            .iter()
            .filter(|event| event.event_type == "SessionRecoveryCompleted")
            .count(),
        1
    );
    let connection = Connection::open(directory.path().join("db/codeagent.sqlite")).unwrap();
    let completed: i64 = connection
        .query_row(
            "SELECT count(*) FROM audit_records WHERE action = 'session.recovery.complete'",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(completed, 1);
    drop((store, connection));

    let restarted = Running::start(directory.path()).await;
    assert_eq!(recovery_status(restarted.addr).await["state"], "Active");
    let accepted = submit(restarted.addr, "alpha").await;
    assert!(accepted.starts_with("HTTP/1.1 202"), "{accepted}");
    restarted.shutdown().await;
}

fn confirm(data: &Path, revision: i64) -> Output {
    Command::new(env!("CARGO_BIN_EXE_codeagent"))
        .arg("confirm-session-recovery")
        .arg("--data-dir")
        .arg(data)
        .args([
            "--session-id",
            "alpha",
            "--expected-revision",
            &revision.to_string(),
        ])
        .output()
        .unwrap()
}

fn fixture() -> tempfile::TempDir {
    let directory = tempfile::tempdir().unwrap();
    let db = directory.path().join("db");
    std::fs::create_dir(&db).unwrap();
    let store = SqliteStore::open(db.join("codeagent.sqlite")).unwrap();
    store
        .create_workspace("w", "local-user", ".", "policy", NOW)
        .unwrap();
    for session in ["alpha", "beta"] {
        store
            .create_session(session, "w", "config-default", RETENTION, NOW)
            .unwrap();
        store
            .create_branch(
                &format!("branch-{session}"),
                session,
                None,
                "genesis",
                "config-default",
                "{}",
                NOW,
            )
            .unwrap();
        let payload = r#"{"source":"diagnostic-fixture"}"#;
        let digest = format!("{:x}", Sha256::digest(payload.as_bytes()));
        store
            .append_event(
                &format!("event-{session}"),
                session,
                None,
                "FixtureEvent",
                1,
                Some(payload),
                &digest,
                None,
                NOW,
            )
            .unwrap();
    }
    directory
}

fn corrupt(path: &Path, session: &str, edit: &str) {
    let connection = Connection::open(path.join("db/codeagent.sqlite")).unwrap();
    assert_eq!(
        connection
            .execute(
                &format!("UPDATE events SET {edit} WHERE session_id = ?1 AND sequence = 1"),
                [session]
            )
            .unwrap(),
        1
    );
}

fn auth() -> String {
    format!("Authorization: Bearer {TOKEN}\r\n")
}

async fn assert_quarantined(addr: SocketAddr, issue: &str) {
    let recovery = recovery_status(addr).await;
    assert_eq!(recovery["state"], "RecoveryError");
    assert_eq!(recovery["issue_code"], issue);
    let rejected = submit(addr, "alpha").await;
    assert!(rejected.starts_with("HTTP/1.1 409"), "{rejected}");
    let problem: Value = serde_json::from_str(rejected.split_once("\r\n\r\n").unwrap().1).unwrap();
    assert_eq!(problem["code"], "session_recovery_required");
    assert_eq!(problem["status"], 409);
    assert_eq!(problem["retryable"], false);
}

async fn recovery_status(addr: SocketAddr) -> Value {
    let snapshot = get(addr, "/api/v1/sessions/alpha/snapshot", &auth()).await;
    assert!(snapshot.starts_with("HTTP/1.1 200"), "{snapshot}");
    let body: Value = serde_json::from_str(snapshot.split_once("\r\n\r\n").unwrap().1).unwrap();
    body["recovery"].clone()
}

async fn assert_healthy_peer(addr: SocketAddr) {
    let admitted = submit(addr, "beta").await;
    assert!(admitted.starts_with("HTTP/1.1 202"), "{admitted}");
}

async fn submit(addr: SocketAddr, session: &str) -> String {
    request(
        addr,
        "POST",
        &format!("/api/v1/sessions/{session}/turns"),
        &format!("{}Content-Type: application/json\r\n", auth()),
        &json!({
            "request_id": format!("new-{session}"),
            "idempotency_key": format!("key-{session}"),
            "input": "local test"
        })
        .to_string(),
    )
    .await
}

struct Running {
    addr: SocketAddr,
    stop: oneshot::Sender<()>,
    job: JoinHandle<std::io::Result<()>>,
}

impl Running {
    async fn start(data: &Path) -> Self {
        let service = LocalService::open(data, loopback(), TOKEN).await.unwrap();
        let addr = service.local_addr().unwrap();
        let (stop, stopped) = oneshot::channel();
        let job = tokio::spawn(service.serve_until(async {
            let _ = stopped.await;
        }));
        Self { addr, stop, job }
    }

    async fn shutdown(self) {
        self.stop.send(()).unwrap();
        timeout(Duration::from_secs(5), self.job)
            .await
            .unwrap()
            .unwrap()
            .unwrap();
    }
}
