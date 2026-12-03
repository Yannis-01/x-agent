//! `SqliteMetaStore` 的单元测试：同一键覆盖、按 transcript 修订排序、整会话原子替换、旧表迁移。

use super::*;
use core_contracts::SessionId;
use serde_json::json;

fn row(session: &str, plugin: &str, name: &str, value: u8, revision: u64) -> MetaRow {
    MetaRow {
        session_id: SessionId::from(session),
        plugin_name: plugin.into(),
        name: name.into(),
        value: json!(value),
        transcript_revision: revision,
        metadata_projection_revision: revision,
        projection_version: 1,
        updated_at: revision,
    }
}

#[test]
fn upsert_overwrites_the_same_key_and_keeps_distinct_plugins() {
    let store = SqliteMetaStore::open_in_memory().unwrap();
    store.upsert(&row("s", "p1", "k", 1, 1)).unwrap();
    store.upsert(&row("s", "p2", "k", 2, 2)).unwrap();
    store.upsert(&row("s", "p1", "k", 3, 3)).unwrap();
    let rows = store.load(&SessionId::from("s")).unwrap();
    assert_eq!(
        rows.iter()
            .map(|row| (row.plugin_name.as_str(), row.value.clone()))
            .collect::<Vec<_>>(),
        [("p2", json!(2)), ("p1", json!(3))]
    );
}

#[test]
fn load_orders_by_transcript_revision_not_updated_at() {
    let store = SqliteMetaStore::open_in_memory().unwrap();
    // updated_at 故意与修订相反：顺序必须由 transcript_revision 决定。
    for (name, revision) in [("a", 5), ("b", 2), ("c", 9)] {
        let mut row = row("s", "p", name, 0, revision);
        row.updated_at = 100 - revision;
        store.upsert(&row).unwrap();
    }
    let names: Vec<_> = store
        .load(&SessionId::from("s"))
        .unwrap()
        .into_iter()
        .map(|row| row.name)
        .collect();
    assert_eq!(names, ["b", "a", "c"]);
}

#[test]
fn replace_session_swaps_the_whole_projection_atomically() {
    let store = SqliteMetaStore::open_in_memory().unwrap();
    store.upsert(&row("s", "p", "old", 1, 1)).unwrap();
    store.upsert(&row("t", "p", "keep", 1, 1)).unwrap();
    let written = store
        .replace_session(
            &SessionId::from("s"),
            &[row("s", "p", "new", 2, 7), row("s", "q", "other", 3, 7)],
            7,
        )
        .unwrap();
    assert!(written);
    let rows = store.load(&SessionId::from("s")).unwrap();
    assert_eq!(
        rows.iter()
            .map(|row| (row.plugin_name.as_str(), row.name.as_str()))
            .collect::<Vec<_>>(),
        [("p", "new"), ("q", "other")]
    );
    assert_eq!(rows[0].transcript_revision, 7);
    assert_eq!(store.load(&SessionId::from("t")).unwrap().len(), 1);
}

#[test]
fn delete_key_removes_only_that_key() {
    let store = SqliteMetaStore::open_in_memory().unwrap();
    store.upsert(&row("s", "p", "a", 1, 1)).unwrap();
    store.upsert(&row("s", "p", "b", 2, 2)).unwrap();
    store.delete_key(&SessionId::from("s"), "p", "a").unwrap();
    let names: Vec<_> = store
        .load(&SessionId::from("s"))
        .unwrap()
        .into_iter()
        .map(|row| row.name)
        .collect();
    assert_eq!(names, ["b"]);
}

#[test]
fn delete_session_removes_only_that_session() {
    let store = SqliteMetaStore::open_in_memory().unwrap();
    store.upsert(&row("s", "p", "k", 1, 1)).unwrap();
    store.upsert(&row("t", "p", "k", 1, 1)).unwrap();
    store.delete_session(&SessionId::from("s")).unwrap();
    assert!(store.load(&SessionId::from("s")).unwrap().is_empty());
    assert_eq!(store.load(&SessionId::from("t")).unwrap().len(), 1);
}

#[test]
fn open_creates_the_schema_on_disk_and_reopens() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("nested").join("session_meta.db");
    SqliteMetaStore::open(&path)
        .unwrap()
        .upsert(&row("s", "p", "k", 7, 3))
        .unwrap();
    let reopened = SqliteMetaStore::open(&path).unwrap();
    let rows = reopened.load(&SessionId::from("s")).unwrap();
    assert_eq!(rows[0].value, json!(7));
    assert_eq!(rows[0].transcript_revision, 3);
    assert_eq!(rows[0].projection_version, 1);
}

#[test]
fn legacy_table_is_migrated_and_its_rows_are_marked_untrusted() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("session_meta.db");
    {
        // 旧版表：只有 name/value/updated_at 三列。
        let connection = rusqlite::Connection::open(&path).unwrap();
        connection
            .execute_batch(
                "CREATE TABLE session_meta (
                     session_id TEXT NOT NULL,
                     plugin_name TEXT NOT NULL,
                     name TEXT NOT NULL,
                     value TEXT NOT NULL,
                     updated_at INTEGER NOT NULL,
                     PRIMARY KEY (session_id, plugin_name, name)
                 );
                 INSERT INTO session_meta VALUES ('s', 'unknown', 'k', '\"v\"', 1);",
            )
            .unwrap();
    }
    let store = SqliteMetaStore::open(&path).unwrap();
    let rows = store.load(&SessionId::from("s")).unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].value, json!("v"));
    // 迁移补列的默认值是 0：读取方据此认定旧行不可信，从事件日志重建。
    assert_eq!(rows[0].projection_version, 0);
    assert_eq!(rows[0].transcript_revision, 0);
    // 迁移后仍可正常写入并替换。
    assert!(
        store
            .replace_session(&SessionId::from("s"), &[row("s", "p", "k", 1, 1)], 1)
            .unwrap()
    );
    assert_eq!(
        store.load(&SessionId::from("s")).unwrap()[0].projection_version,
        1
    );
}

#[test]
fn replace_session_ignores_an_older_checkpoint() {
    let store = SqliteMetaStore::open_in_memory().unwrap();
    let session = SessionId::from("s");
    assert!(
        store
            .replace_session(&session, &[row("s", "p", "k", 11, 11)], 11)
            .unwrap()
    );
    // 较慢的旧提交（修订 10）试图整体替换：必须跳过，不能把修订 11 的值降级。
    let written = store
        .replace_session(&session, &[row("s", "p", "k", 10, 10)], 10)
        .unwrap();
    assert!(!written);
    let rows = store.load(&session).unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].transcript_revision, 11);
    assert_eq!(rows[0].value, json!(11));
    // 同一水位重复写入是允许的（恢复/重试会重复落同一份快照）。
    assert!(
        store
            .replace_session(&session, &[row("s", "p", "k", 12, 11)], 11)
            .unwrap()
    );
}

#[test]
fn replace_session_can_clear_the_whole_projection_at_a_newer_checkpoint() {
    let store = SqliteMetaStore::open_in_memory().unwrap();
    let session = SessionId::from("s");
    store
        .replace_session(&session, &[row("s", "p", "k", 1, 3)], 3)
        .unwrap();
    // 全部键被删除时行数组为空，水位仍由参数携带：空快照可以覆盖旧行……
    assert!(store.replace_session(&session, &[], 4).unwrap());
    assert!(store.load(&session).unwrap().is_empty());
    // ……但空快照也不能把更新的水位降级。
    store
        .replace_session(&session, &[row("s", "p", "k", 5, 6)], 6)
        .unwrap();
    assert!(!store.replace_session(&session, &[], 5).unwrap());
    assert_eq!(store.load(&session).unwrap()[0].transcript_revision, 6);
}

/// 空投影也要保留水位：清空到 N+1 之后，修订 N 的旧快照必须被拒绝，投影保持为空。
#[test]
fn a_cleared_projection_keeps_the_watermark_and_rejects_older_snapshots() {
    let store = SqliteMetaStore::open_in_memory().unwrap();
    let session = SessionId::from("s");
    assert!(
        store
            .replace_session(&session, &[row("s", "p", "k", 1, 3)], 3)
            .unwrap()
    );
    assert_eq!(store.checkpoint(&session).unwrap(), Some(3));
    // 清空到 4：行没了，但水位必须留下。
    assert!(store.replace_session(&session, &[], 4).unwrap());
    assert!(store.load(&session).unwrap().is_empty());
    assert_eq!(store.checkpoint(&session).unwrap(), Some(4));
    // 修订 3 的旧非空快照不能把已清空的投影写回来。
    assert!(
        !store
            .replace_session(&session, &[row("s", "p", "k", 1, 3)], 3)
            .unwrap()
    );
    assert!(store.load(&session).unwrap().is_empty());
    assert_eq!(store.checkpoint(&session).unwrap(), Some(4));
    // 同一水位允许重写：重建幂等，不算冲突。
    assert!(store.replace_session(&session, &[], 4).unwrap());
    assert_eq!(store.checkpoint(&session).unwrap(), Some(4));
}

/// 整会话删除同时清掉水位，之后同 ID 的新会话可以从头写入。
#[test]
fn deleting_a_session_clears_its_watermark() {
    let store = SqliteMetaStore::open_in_memory().unwrap();
    let session = SessionId::from("s");
    assert!(store.replace_session(&session, &[], 5).unwrap());
    assert_eq!(store.checkpoint(&session).unwrap(), Some(5));
    store.delete_session(&session).unwrap();
    assert!(store.load(&session).unwrap().is_empty());
    assert_eq!(store.checkpoint(&session).unwrap(), None);
    assert!(
        store
            .replace_session(&session, &[row("s", "p", "k", 1, 3)], 3)
            .unwrap()
    );
    assert_eq!(store.checkpoint(&session).unwrap(), Some(3));
}
