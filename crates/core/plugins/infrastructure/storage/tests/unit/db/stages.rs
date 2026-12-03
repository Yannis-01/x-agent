use super::{Connection, StorageError, StorageStage, run};

#[test]
fn ut_database_commit_unknown() {
    let db = Connection::open_in_memory().unwrap();
    db.execute_batch(
        "PRAGMA foreign_keys=ON;
         CREATE TABLE parent(id INTEGER PRIMARY KEY);
         CREATE TABLE child(id INTEGER REFERENCES parent(id) DEFERRABLE INITIALLY DEFERRED);",
    )
    .unwrap();
    let mut calls = 0;
    let result = run(&db, |connection| {
        calls += 1;
        connection
            .execute("INSERT INTO child VALUES (7)", [])
            .unwrap();
        Ok(())
    });
    assert!(matches!(
        result,
        Err(StorageError::UnknownState {
            stage: StorageStage::Commit,
            recovery: None,
            ..
        })
    ));
    assert_eq!(calls, 1);
    assert!(db.is_autocommit());
    let rows: i64 = db
        .query_row("SELECT count(*) FROM child", [], |row| row.get(0))
        .unwrap();
    assert_eq!(rows, 0);
}

/// 提交因锁竞争失败且回滚已确认时，连接仍是可用的明确状态。
#[test]
fn ut_database_commit_busy_with_confirmed_rollback_keeps_the_connection() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("data.sqlite");
    let writer = Connection::open(&path).unwrap();
    writer.busy_timeout(std::time::Duration::ZERO).unwrap();
    writer
        .execute_batch("CREATE TABLE t(id INTEGER PRIMARY KEY)")
        .unwrap();
    // 另一个连接持有读事务，提交时拿不到独占锁。
    let reader = Connection::open(&path).unwrap();
    reader
        .execute_batch("BEGIN; SELECT count(*) FROM t;")
        .unwrap();
    let result = run(&writer, |db| {
        db.execute("INSERT INTO t VALUES (1)", [])
            .map_err(|error| super::db_error(StorageStage::Write, error))?;
        Ok(())
    });
    assert!(matches!(result, Err(StorageError::ResourceBusy)));
    assert!(writer.is_autocommit());
    drop(reader);
    writer.execute("INSERT INTO t VALUES (2)", []).unwrap();
    let rows: i64 = writer
        .query_row("SELECT count(*) FROM t", [], |row| row.get(0))
        .unwrap();
    assert_eq!(rows, 1);
}
