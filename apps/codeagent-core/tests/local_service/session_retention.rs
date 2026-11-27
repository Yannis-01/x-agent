//! 保留截止时间来自有归属校验的同一快照读取副本。

use super::{Duration, LocalService, TOKEN, get, loopback, oneshot, timeout};
use codeagent_plugin_session_management::storage::SqliteStore;
use serde_json::Value;

#[tokio::test]
async fn snapshot_projects_the_recorded_deadline_and_tolerates_unknown_legacy_values() {
    let data = tempfile::tempdir().unwrap();
    let directory = data.path().join("db");
    std::fs::create_dir(&directory).unwrap();
    let sqlite = SqliteStore::open(directory.join("codeagent.sqlite")).unwrap();
    let created = "2027-01-01T00:00:00Z";
    sqlite
        .create_workspace(
            "test-retention",
            "local-user",
            "../../crates/core/runtime/bootstrap",
            "fixture",
            created,
        )
        .unwrap();
    for (session, retention) in [("dated", "2027-04-01T00:00:00Z"), ("legacy", "unknown")] {
        sqlite
            .create_session(session, "test-retention", "config", retention, created)
            .unwrap();
    }
    drop(sqlite);
    let service = LocalService::open(data.path(), loopback(), TOKEN)
        .await
        .unwrap();
    let address = service.local_addr().unwrap();
    let headers = format!("Authorization: Bearer {TOKEN}\r\n");
    let (stop, stopping) = oneshot::channel();
    let task = tokio::spawn(service.serve_until(async {
        let _ = stopping.await;
    }));
    for (session, expected) in [("dated", Some(1_806_537_600)), ("legacy", None)] {
        let path = format!("/api/v1/sessions/{session}/snapshot");
        let response = get(address, &path, &headers).await;
        assert!(response.starts_with("HTTP/1.1 200"), "{response}");
        let body: Value = serde_json::from_str(response.split_once("\r\n\r\n").unwrap().1).unwrap();
        assert_eq!(
            body.get("retention_until_unix_seconds")
                .and_then(Value::as_i64),
            expected
        );
    }
    stop.send(()).unwrap();
    timeout(Duration::from_secs(5), task)
        .await
        .unwrap()
        .unwrap()
        .unwrap();
}
