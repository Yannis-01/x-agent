use super::*;
use rusqlite::{Error, ffi};

fn sqlite(code: i32) -> StorageError {
    Error::SqliteFailure(ffi::Error::new(code), None).into()
}

#[test]
fn only_fatal_primary_errors_trip_the_runtime_latch() {
    for (code, expected) in [
        (ffi::SQLITE_CORRUPT, RuntimeStorageFault::Corrupt),
        (ffi::SQLITE_NOTADB, RuntimeStorageFault::Corrupt),
        (ffi::SQLITE_FULL, RuntimeStorageFault::DiskFull),
    ] {
        let isolated = SqliteStore::open_in_memory().unwrap();
        assert!(
            isolated
                .with_connection::<()>(|_| Err(sqlite(code)))
                .is_err()
        );
        assert_eq!(isolated.runtime_fault(), None);
        let store = isolated.with_runtime_health();
        for error in [
            sqlite(ffi::SQLITE_BUSY_SNAPSHOT),
            sqlite(ffi::SQLITE_LOCKED_SHAREDCACHE),
            sqlite(ffi::SQLITE_CONSTRAINT_TRIGGER),
            sqlite(ffi::SQLITE_IOERR),
            StorageError::ReadTimeout,
            StorageError::WriteContention,
            StorageError::Conflict("database or disk is full".into()),
            StorageError::Recovery("alternate image invalid".into()),
        ] {
            assert!(store.with_connection::<()>(|_| Err(error)).is_err());
            assert_eq!(store.runtime_fault(), None);
        }
        assert!(store.with_connection::<()>(|_| Err(sqlite(code))).is_err());
        assert_eq!(store.runtime_fault(), Some(expected));
        assert_eq!(store.clone().runtime_fault(), Some(expected));
    }
}

#[test]
fn real_sqlite_full_rolls_back_and_closes_followup_writes() {
    let store = SqliteStore::open_in_memory().unwrap().with_runtime_health();
    store
        .with_connection(|writer| {
            writer.execute_batch("CREATE TABLE test_pages (value BLOB)")?;
            let pages: i64 = writer.pragma_query_value(None, "page_count", |row| row.get(0))?;
            writer.pragma_update(None, "max_page_count", pages)?;
            Ok(())
        })
        .unwrap();
    let result = store.with_immediate_write_transaction(|transaction| {
        transaction.execute(
            "INSERT INTO test_pages(value) VALUES (zeroblob(1048576))",
            [],
        )?;
        Ok(())
    });
    assert!(
        matches!(result, Err(StorageError::Sqlite(Error::SqliteFailure(code, _))) if code.code == ErrorCode::DiskFull)
    );
    assert_eq!(store.runtime_fault(), Some(RuntimeStorageFault::DiskFull));
    assert!(matches!(
        store.with_transaction(|_| Ok(())),
        Err(StorageError::RuntimeFault(RuntimeStorageFault::DiskFull))
    ));
    let count: u64 = store
        .with_read_connection(|reader| {
            Ok(reader.query_row("SELECT COUNT(*) FROM test_pages", [], |row| row.get(0))?)
        })
        .unwrap();
    assert_eq!(count, 0);
}
