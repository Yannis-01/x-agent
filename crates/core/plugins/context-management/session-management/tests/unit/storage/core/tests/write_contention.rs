//! 核对可重试争用的事务边界，防止把提交阶段错误误作已回滚。

use super::*;
use rusqlite::{
    ffi,
    hooks::{AuthAction, AuthContext, Authorization, TransactionOperation},
};
use std::time::Duration;

#[test]
fn callback_contention_reports_conflict_only_after_rollback() {
    let mut database = Connection::open_in_memory().unwrap();
    database
        .execute_batch("CREATE TABLE marker (id INTEGER)")
        .unwrap();
    let result: StorageResult<()> =
        immediate_write_transaction(&Default::default(), &mut database, |transaction| {
            transaction.execute("INSERT INTO marker VALUES (1)", [])?;
            Err(rusqlite::Error::SqliteFailure(ffi::Error::new(ffi::SQLITE_BUSY), None).into())
        });
    assert!(matches!(result, Err(StorageError::WriteContention)));
    assert!(database.is_autocommit());
    assert_eq!(marker_count(&database), 0);
}

#[test]
fn failed_rollback_keeps_the_error_and_fences_uncommitted_writes_from_receipt_reads() {
    let store = SqliteStore::open_in_memory().unwrap();
    store
        .with_connection(|connection| {
            connection.execute_batch("CREATE TABLE marker (id INTEGER)")?;
            connection.authorizer(Some(|context: AuthContext<'_>| match context.action {
                AuthAction::Transaction {
                    operation: TransactionOperation::Rollback,
                } => Authorization::Deny,
                _ => Authorization::Allow,
            }));
            Ok(())
        })
        .unwrap();
    let result: StorageResult<()> = store.with_immediate_write_transaction(|transaction| {
        transaction.execute("INSERT INTO marker VALUES (1)", [])?;
        Err(rusqlite::Error::SqliteFailure(ffi::Error::new(ffi::SQLITE_BUSY), None).into())
    });
    assert!(matches!(result, Err(StorageError::Sqlite(error)) if is_lock_contention(&error)));
    assert!(matches!(
        store.with_connection(|connection| Ok(marker_count(connection))),
        Err(StorageError::UnsettledTransaction)
    ));
    assert!(matches!(
        store.with_immediate_write_transaction(|_| Ok(())),
        Err(StorageError::UnsettledTransaction)
    ));
}

#[test]
fn contention_at_commit_keeps_the_raw_error() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("rollback-journal.sqlite");
    let mut writer = Connection::open(&path).unwrap();
    writer
        .execute_batch("PRAGMA journal_mode=DELETE; CREATE TABLE marker (id INTEGER)")
        .unwrap();
    writer.busy_timeout(Duration::from_millis(25)).unwrap();
    let reader = Connection::open(path).unwrap();
    reader.execute_batch("BEGIN").unwrap();
    assert_eq!(marker_count(&reader), 0);
    // 在 DELETE 日志模式下，读事务允许 BEGIN IMMEDIATE，却阻止提交取得独占锁。
    let result = immediate_write_transaction(&Default::default(), &mut writer, |transaction| {
        transaction.execute("INSERT INTO marker VALUES (1)", [])?;
        Ok(())
    });
    assert!(matches!(result, Err(StorageError::Sqlite(error)) if is_lock_contention(&error)));
    reader.execute_batch("ROLLBACK").unwrap();
    assert_eq!(marker_count(&writer), 0);
}

#[test]
fn restoring_connection_settings_after_commit_is_never_write_contention() {
    let store = SqliteStore::open_in_memory().unwrap();
    store
        .with_connection(|connection| {
            connection.execute_batch("CREATE TABLE marker (id INTEGER)")?;
            connection.authorizer(Some(|context: AuthContext<'_>| match context.action {
                AuthAction::Pragma {
                    pragma_name: "synchronous",
                    pragma_value: Some("1"),
                } => Authorization::Deny,
                _ => Authorization::Allow,
            }));
            Ok(())
        })
        .unwrap();
    let result = store.with_durable_immediate_write_transaction(|transaction| {
        transaction.execute("INSERT INTO marker VALUES (1)", [])?;
        Ok(())
    });
    assert!(matches!(result, Err(StorageError::Sqlite(_))));
    assert_eq!(
        store
            .with_connection(|connection| Ok(marker_count(connection)))
            .unwrap(),
        1
    );
}

#[test]
fn write_observation_counts_each_transaction_once_after_releasing_the_writer() {
    let store = SqliteStore::open_in_memory().unwrap();
    let connection = store.connection.clone();
    let received = Arc::new(Mutex::new(Vec::new()));
    let recorded = received.clone();
    let store = store.with_write_transaction_observer(move |_, outcome| {
        assert!(
            connection.try_lock().is_ok(),
            "指标回调不得持有 SQLite 写锁"
        );
        recorded.lock().unwrap().push(outcome);
    });
    store.with_read_transaction(|_| Ok(())).unwrap();
    store.with_transaction(|_| Ok(())).unwrap();
    let rejected =
        store.with_immediate_write_transaction::<()>(|_| Err(StorageError::TurnConflict));
    assert!(matches!(rejected, Err(StorageError::TurnConflict)));
    store.with_durable_transaction(|_| Ok(())).unwrap();
    let busy = store
        .with_durable_immediate_write_transaction::<()>(|_| Err(StorageError::WriteContention));
    assert!(matches!(busy, Err(StorageError::WriteContention)));
    assert_eq!(
        *received.lock().unwrap(),
        [
            WriteTransactionOutcome::Ok,
            WriteTransactionOutcome::Error,
            WriteTransactionOutcome::Ok,
            WriteTransactionOutcome::Contention
        ]
    );
}

fn marker_count(connection: &Connection) -> u32 {
    connection
        .query_row("SELECT count(*) FROM marker", [], |row| row.get(0))
        .unwrap()
}
