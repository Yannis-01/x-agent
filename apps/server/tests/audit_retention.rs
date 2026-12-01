//! 运行中的可写服务会清理过期审计记录。

use codeagent_plugin_session_management::storage::SqliteStore;
use core_bootstrap::LocalService;
use rusqlite::Connection;
use std::{fs, time::Duration};

#[tokio::test]
async fn writable_service_prunes_expired_audit_on_its_first_tick() {
    let data = tempfile::tempdir().unwrap();
    let db = data.path().join("db");
    fs::create_dir(&db).unwrap();
    let database = db.join("codeagent.sqlite");
    let store = SqliteStore::open(&database).unwrap();
    for (id, retained_until) in [
        ("expired", "2000-01-01T00:00:00Z"),
        ("active", "2999-01-01T00:00:00Z"),
    ] {
        store
            .append_audit(
                id,
                "2000-01-01T00:00:00Z",
                "trace",
                "request",
                "local-user",
                "attachment.gc",
                "fixture",
                "removed",
                "digest",
                retained_until,
            )
            .unwrap();
    }
    drop(store);

    let service = LocalService::open(data.path(), "127.0.0.1:0".parse().unwrap(), "launcher")
        .await
        .unwrap();
    let (stop, stopped) = tokio::sync::oneshot::channel();
    let task = tokio::spawn(service.serve_until(async move {
        let _ = stopped.await;
    }));
    let observer = Connection::open(database).unwrap();
    let active_count = tokio::time::timeout(Duration::from_secs(8), async {
        loop {
            let counts: (i64, i64) = observer
                .query_row(
                    "SELECT
                 (SELECT count(*) FROM audit_records WHERE audit_id = 'expired'),
                 (SELECT count(*) FROM audit_records WHERE audit_id = 'active')",
                    [],
                    |row| Ok((row.get(0)?, row.get(1)?)),
                )
                .unwrap();
            if counts.0 == 0 {
                break counts.1;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .unwrap();
    assert_eq!(active_count, 1);
    stop.send(()).unwrap();
    task.await.unwrap().unwrap();
}
