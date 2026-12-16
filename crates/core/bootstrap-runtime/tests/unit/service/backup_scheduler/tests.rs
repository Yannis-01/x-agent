//! 验证 WAL 基线更新会话备份位置。

use crate::ServerState;
use crate::service::ServiceState;
use crate::service::backup_scheduler::BackupScheduler;
use crate::service::backup_status;
use axum::{
    Extension,
    body::to_bytes,
    extract::{Path, State},
};
use codeagent_plugin_session_management::storage::SqliteStore;
use std::sync::Arc;

const UTC_NOW: &str = "2026-11-22T00:00:00Z";

fn fixture() -> (tempfile::TempDir, BackupScheduler) {
    let temp = tempfile::tempdir().unwrap();
    let database = temp.path().join("live.sqlite");
    let store = SqliteStore::open(&database).unwrap();
    store
        .create_workspace("w", "u", "/workspace", "p", UTC_NOW)
        .unwrap();
    store
        .create_session("s", "w", "c", "2027-02-20T00:00:00Z", UTC_NOW)
        .unwrap();
    store
        .append_event(
            "e1",
            "s",
            None,
            "message.saved",
            1,
            Some("{}"),
            "digest",
            None,
            UTC_NOW,
        )
        .unwrap();
    let scheduler = BackupScheduler::new(
        store.clone(),
        Arc::new(store),
        database,
        temp.path().join("backups"),
        Default::default(),
        Default::default(),
    );
    (temp, scheduler)
}

#[tokio::test]
async fn idle_wal_base_updates_the_session_backup_position_without_an_incremental_segment() {
    let (_directory, scheduler) = fixture();
    scheduler
        .run_once(Some("2026-11-22 03:00:00"), None)
        .unwrap();
    scheduler
        .store
        .append_event(
            "e2",
            "s",
            None,
            "message.saved",
            1,
            Some("{}"),
            "digest",
            None,
            "2026-11-22T00:01:00Z",
        )
        .unwrap();
    scheduler.finish_wal_capture().unwrap();
    scheduler.finish_wal_capture().unwrap();
    let candidate = crate::service::backup_catalog::continuous::candidates(&scheduler.directory)
        .unwrap()
        .pop()
        .unwrap();
    assert_eq!(candidate.base.sessions[0].last_event_sequence, Some(2));
    assert!(candidate.record.is_none());
    let response = backup_status::get_session_backup(
        State(ServerState::with_storage(scheduler.store.clone())),
        Path("s".into()),
        Extension(scheduler.status.clone()),
        Extension(ServiceState::Ready),
    )
    .await;
    let body = to_bytes(response.into_body(), 4096).await.unwrap();
    let view: serde_json::Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(view["recoverable_cursor"], "s:2");
    assert_eq!(view["current_cursor"], "s:2");
    assert!(view["possible_event_loss_window"].is_null());
}
