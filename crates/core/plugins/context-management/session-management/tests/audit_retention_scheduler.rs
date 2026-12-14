use agent_runtime_activity::DetachedWrites;
use codeagent_plugin_session_management::storage::SqliteStore;
use std::{fs::File, sync::Arc, time::Duration};
use tokio::sync::watch;

#[tokio::test]
async fn maintenance_preserves_expired_audit_until_the_write_gate_reopens() {
    let directory = tempfile::tempdir().unwrap();
    let database = directory.path().join("audit.sqlite");
    let lock = Arc::new(File::create_new(directory.path().join("instance.lock")).unwrap());
    let store = SqliteStore::open(&database).unwrap();
    store
        .append_audit(
            "expired",
            "2020-01-01T00:00:00Z",
            "trace",
            "request",
            "local-user",
            "fixture.test",
            "fixture",
            "complete",
            "digest",
            "2020-01-02T00:00:00Z",
        )
        .unwrap();
    let raw = rusqlite::Connection::open(database).unwrap();
    let writes = DetachedWrites::default();
    writes.pause();
    let (stop, signal) = watch::channel(false);
    let worker = store.spawn_audit_retention(signal, lock, writes.clone());

    assert!(
        tokio::time::timeout(Duration::from_millis(250), wait_for_removal(&raw))
            .await
            .is_err()
    );
    writes.resume();
    tokio::time::timeout(Duration::from_secs(1), wait_for_removal(&raw))
        .await
        .unwrap();
    stop.send(true).unwrap();
    worker.await.unwrap();
}

async fn wait_for_removal(raw: &rusqlite::Connection) {
    while raw
        .query_row(
            "SELECT EXISTS(SELECT 1 FROM audit_records WHERE audit_id='expired')",
            [],
            |row| row.get::<_, bool>(0),
        )
        .unwrap()
    {
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}
