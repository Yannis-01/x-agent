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
