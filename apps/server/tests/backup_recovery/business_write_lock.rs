//! 通过生产 Session 创建入口验证暂时写锁不会生成半成品或丢弃原幂等键。

use super::*;
use codeagent_plugin_session_management::storage::WalCaptureRecord;
use rusqlite::Connection;
use std::{path::Path, time::Instant};

const LOCK_DEADLINE: Duration = Duration::from_secs(15);
const WAL_MARKER: &str = "lock-drill-wal-marker";

#[ignore = "V1 持久 Turn 引擎已由 9fb1d720 下线，夹具等待迁移到 V2 入口"]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn live_session_write_lock_returns_retryable_conflict_and_same_command_can_commit_after_release()
 {
    let temp = tempfile::tempdir().unwrap();
    let data = temp.path();
    let service = LocalService::open(data, "127.0.0.1:0".parse().unwrap(), TOKEN)
        .await
        .unwrap();
    let addr = service.local_addr().unwrap();
    let (stop, stopping) = oneshot::channel();
    let task = tokio::spawn(service.serve_until(async {
        let _ = stopping.await;
    }));
    wait_for_initial_archive(data, addr).await;
    let database = data.join("db/codeagent.sqlite");
    let writer = Connection::open(database).unwrap();
    writer.execute_batch("BEGIN IMMEDIATE").unwrap();

    let command = serde_json::json!({
        "session_id": "lock-retry-session",
        "workspace_id": "workspace-local",
        "title": "SQLite write admission drill",
        "config_profile": "default",
        "request_id": "lock-retry-request",
        "idempotency_key": "lock-retry-key"
    })
    .to_string();
    let started = Instant::now();
    let response = request_with_deadline(
        addr,
        "POST",
        "/api/v1/sessions",
        &format!("Authorization: Bearer {TOKEN}\r\n"),
        &command,
        LOCK_DEADLINE,
    )
    .await;
    assert!(response.starts_with("HTTP/1.1 409"), "{response}");
    assert!(started.elapsed() >= Duration::from_secs(4));
    let body: Value = serde_json::from_str(response.split_once("\r\n\r\n").unwrap().1).unwrap();
    assert_eq!(body["code"], "conflict");
    assert_eq!(body["retryable"], true);
    assert_eq!(body["request_id"], "lock-retry-request");
    assert!(body["retry_after"].is_null());
    assert!(!response.contains("SQLite"));
    assert_eq!(persisted_writes(&writer), (0, 0, 0));

    writer.execute_batch("ROLLBACK").unwrap();
    for _ in 0..2 {
        let response = request(addr, "POST", "/api/v1/sessions", &command).await;
        assert!(response.starts_with("HTTP/1.1 201"), "{response}");
    }
    let mut changed: Value = serde_json::from_str(&command).unwrap();
    changed["title"] = "Different request with the same idempotency key".into();
    let response = request(addr, "POST", "/api/v1/sessions", &changed.to_string()).await;
    assert!(response.starts_with("HTTP/1.1 409"), "{response}");
    let body: Value = serde_json::from_str(response.split_once("\r\n\r\n").unwrap().1).unwrap();
    assert_eq!(body["retryable"], false);
    assert_eq!(persisted_writes(&writer), (1, 1, 1));
    let status = json_body(&request(addr, "GET", "/api/v1/status", "").await);
    assert_eq!(status["status"], "ready");
    stop.send(()).unwrap();
    timeout(Duration::from_secs(5), task)
        .await
        .unwrap()
        .unwrap()
        .unwrap();
}

pub(super) async fn wait_for_initial_archive(data: &Path, addr: SocketAddr) {
    let generation = timeout(LOCK_DEADLINE, continuous::wait_for_generation(data))
        .await
        .expect("服务没有发布初始 WAL 基线");
    let response = request(
        addr,
        "POST",
        "/api/v1/sessions",
        &serde_json::json!({"session_id": WAL_MARKER}).to_string(),
    )
    .await;
    assert!(response.starts_with("HTTP/1.1 201"), "{response}");
    let response = request(
        addr,
        "POST",
        &format!("/api/v1/sessions/{WAL_MARKER}/turns"),
        r#"{"request_id":"lock-drill-wal-marker","idempotency_key":"lock-drill-wal-marker","input":"lock drill archive marker"}"#,
    )
    .await;
    assert!(response.starts_with("HTTP/1.1 202"), "{response}");
    // 等增量归档覆盖服务写入的标记，再注入外部写锁，避免与初次检查点争用。
    timeout(LOCK_DEADLINE, async {
        while !archive_contains_marker(&generation) {
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
    })
    .await
    .expect("首个 WAL 归档没有覆盖写锁演练标记");
}

fn archive_contains_marker(generation: &Path) -> bool {
    fs::read(generation.join("archive.json"))
        .ok()
        .and_then(|bytes| serde_json::from_slice::<WalCaptureRecord>(&bytes).ok())
        .is_some_and(|record| {
            record.replayed.sessions.iter().any(|session| {
                session.session_id == WAL_MARKER && session.last_event_sequence.is_some()
            })
        })
}

fn persisted_writes(db: &Connection) -> (i64, i64, i64) {
    db.query_row(
        "SELECT (SELECT count(*) FROM sessions WHERE session_id='lock-retry-session'),
                (SELECT count(*) FROM session_branches WHERE session_id='lock-retry-session'),
                (SELECT count(*) FROM session_create_receipts WHERE idempotency_key='lock-retry-key')",
        [],
        |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
    )
    .unwrap()
}
