//! 读连接租约、过期和文件绑定的回归测试。

use super::*;
use crate::storage::SqliteStore;

#[test]
fn writer_and_reader_connections_cap_the_page_cache() {
    let temporary = tempfile::tempdir().unwrap();
    let path = temporary.path().join("primary.sqlite");
    let store = SqliteStore::open_with_read_connections(&path, 1).unwrap();
    let writer_cache: i64 = store
        .with_connection(|connection| {
            Ok(connection.pragma_query_value(None, "cache_size", |row| row.get(0))?)
        })
        .unwrap();
    assert_eq!(writer_cache, -crate::storage::core::PAGE_CACHE_KIB);
    store.list_session_ids().unwrap();
    let pool = store.readers.as_ref().unwrap();
    let mut uninterruptible = None::<fn() -> bool>;
    let lease = pool
        .checkout(Instant::now() + READ_TIMEOUT, &mut uninterruptible)
        .unwrap();
    let reader_cache: i64 = lease
        .connection
        .as_ref()
        .unwrap()
        .pragma_query_value(None, "cache_size", |row| row.get(0))
        .unwrap();
    assert_eq!(reader_cache, -crate::storage::core::PAGE_CACHE_KIB);
}

#[test]
fn a_checked_out_connection_enforces_capacity_until_returned() {
    let temporary = tempfile::tempdir().unwrap();
    let path = temporary.path().join("primary.sqlite");
    let store = SqliteStore::open_with_read_connections(&path, 1).unwrap();
    let pool = store.readers.as_ref().unwrap();
    let mut uninterruptible = None::<fn() -> bool>;
    let lease = pool
        .checkout(Instant::now() + READ_TIMEOUT, &mut uninterruptible)
        .unwrap();
    assert!(matches!(
        pool.checkout(
            Instant::now() + Duration::from_millis(5),
            &mut uninterruptible
        ),
        Err(StorageError::ReadTimeout)
    ));
    let mut cancelled = Some(|| true);
    assert!(matches!(
        pool.checkout(Instant::now() + READ_TIMEOUT, &mut cancelled),
        Err(StorageError::Sqlite(rusqlite::Error::SqliteFailure(error, _)))
            if error.code == rusqlite::ErrorCode::OperationInterrupted
    ));
    drop(lease);
    assert!(
        pool.checkout(Instant::now() + READ_TIMEOUT, &mut uninterruptible)
            .is_ok()
    );
}

#[test]
fn an_idle_connection_is_reused_and_reaped_after_expiry() {
    let temporary = tempfile::tempdir().unwrap();
    let path = temporary.path().join("primary.sqlite");
    let store = SqliteStore::open_with_read_connections(&path, 1).unwrap();
    let pool = store.readers.as_ref().unwrap();
    assert!(pool.state.lock().unwrap().idle.is_empty());
    store.list_session_ids().unwrap();
    let mut uninterruptible = None::<fn() -> bool>;
    let lease = pool
        .checkout(Instant::now() + READ_TIMEOUT, &mut uninterruptible)
        .unwrap();
    assert!(lease.connection.is_some());
    drop(lease);
    pool.state.lock().unwrap().idle[0].0 = Instant::now() - IDLE_TIMEOUT;
    let lease = pool
        .checkout(Instant::now() + READ_TIMEOUT, &mut uninterruptible)
        .unwrap();
    assert!(lease.connection.is_none());
}

#[test]
fn reopened_reader_rejects_a_database_with_a_new_file_identity() {
    let temporary = tempfile::tempdir().unwrap();
    let path = temporary.path().join("primary.sqlite");
    drop(SqliteStore::open(&path).unwrap());
    let pool = ReadPool::new(&path, 1).unwrap();
    let identity_path = path.with_extension("original");
    std::fs::rename(&path, &identity_path).unwrap();
    drop(SqliteStore::open(&path).unwrap());
    assert!(matches!(
        pool.open_connection(),
        Err(StorageError::ReadDatabaseIdentity)
    ));
}
