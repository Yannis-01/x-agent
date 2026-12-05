//! 在开放业务连接前，用同一组生产 SQL 脚本和 SQLx 校验并迁移数据库。

use crate::storage::{StorageError, StorageResult};
use futures_core::future::BoxFuture;
use futures_executor::block_on;
use rusqlite::{Connection, DatabaseName, backup::Backup, ffi};
use sqlx_core::{
    connection::{ConnectOptions, Connection as _},
    error::BoxDynError,
    executor::Executor,
    migrate::{MigrateError, Migration, MigrationSource, MigrationType, Migrator},
    query_scalar::query_scalar,
};
use sqlx_sqlite::{SqliteConnectOptions, SqliteConnection, SqliteSynchronous};
use std::{
    path::Path,
    sync::atomic::{AtomicU64, Ordering},
    time::Duration,
};

mod history;
use history::{migration_count, read_history, reconcile_history, record_migration};

include!(concat!(env!("OUT_DIR"), "/migrations.rs"));
static MEMORY_SEQUENCE: AtomicU64 = AtomicU64::new(0);

#[derive(Debug)]
struct EmbeddedMigrations;

impl MigrationSource<'static> for EmbeddedMigrations {
    fn resolve(self) -> BoxFuture<'static, Result<Vec<Migration>, BoxDynError>> {
        Box::pin(async {
            Ok(SQL_FILES
                .iter()
                .map(|&(version, description, filename, sql)| {
                    Migration::new(
                        version,
                        description.into(),
                        MigrationType::from_filename(filename),
                        sql.into(),
                        sql.starts_with("-- no-transaction"),
                    )
                })
                .collect())
        })
    }
}

pub(super) fn open_in_memory() -> StorageResult<Connection> {
    let (connection, options) = named_memory()?;
    run(options)?;
    Ok(connection)
}

fn named_memory() -> StorageResult<(Connection, SqliteConnectOptions)> {
    let name = format!(
        "file:codeagent-schema-{}?mode=memory&cache=shared",
        MEMORY_SEQUENCE.fetch_add(1, Ordering::Relaxed)
    );
    // 命名内存库只在本进程共享。rusqlite 持有连接，SQLx 关闭时不会销毁数据库。
    Ok((
        Connection::open(&name)?,
        sqlx_options(Path::new(&name))
            .in_memory(true)
            .shared_cache(true),
    ))
}

pub(super) fn initialize(connection: &mut Connection, path: Option<&Path>) -> StorageResult<()> {
    if connection.is_readonly(DatabaseName::Main)? {
        return Err(StorageError::Sqlite(rusqlite::Error::SqliteFailure(
            ffi::Error::new(ffi::SQLITE_READONLY),
            None,
        )));
    }
    match path {
        Some(path) => run(sqlx_options(path)),
        None => {
            // 匿名库不能由第二条连接直接打开。迁移完整快照后整体提交，保留已有内存记录。
            let (mut scratch, options) = named_memory()?;
            copy_database(connection, &mut scratch)?;
            run(options)?;
            copy_database(&scratch, connection)
        }
    }
}

fn copy_database(source: &Connection, destination: &mut Connection) -> StorageResult<()> {
    let backup = Backup::new(source, destination)?;
    backup.run_to_completion(128, Duration::from_millis(1), None)?;
    Ok(())
}

fn sqlx_options(path: &Path) -> SqliteConnectOptions {
    SqliteConnectOptions::new()
        .filename(path)
        .foreign_keys(true)
        .synchronous(SqliteSynchronous::Full)
        .busy_timeout(Duration::from_secs(5))
}

fn run(options: SqliteConnectOptions) -> StorageResult<()> {
    block_on(async {
        let mut connection = options.connect().await.map_err(MigrateError::from)?;
        let migration = apply(&mut connection).await;
        // 返回前等待 SQLx 释放临时副本和 WAL 句柄，尤其是 Windows 上。
        let closed = connection.close().await;
        migration?;
        closed?;
        Ok::<_, MigrateError>(())
    })
    .map_err(migration_error)
}

fn migration_error(error: MigrateError) -> StorageError {
    StorageError::Migration(Box::new(error))
}

async fn apply(connection: &mut SqliteConnection) -> Result<(), MigrateError> {
    // SQLite 的 SQLx 迁移锁为空操作，外层写事务串行化探测和应用。
    // SQLx 自带的逐脚本事务成为保存点，确保整个计划和备份账本一起提交。
    let mut transaction = connection.begin_with("BEGIN IMMEDIATE").await?;
    let migrator = Migrator::new(EmbeddedMigrations).await?;
    let history = read_history(&mut transaction).await?;
    let had_workspaces: bool = query_scalar(
        "SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE type = 'table' AND name = 'workspaces')",
    )
    .fetch_one(&mut *transaction)
    .await?;
    reconcile_history(&mut transaction, &migrator, &history).await?;
    migrator.run(&mut *transaction).await?;
    transaction
        .execute(
            "INSERT INTO schema_migrations(version, description, checksum, applied_at)
             SELECT printf('%03d', version), description, lower(hex(checksum)), installed_on
             FROM _sqlx_migrations WHERE success
             ON CONFLICT(version) DO UPDATE SET description = excluded.description,
                 checksum = excluded.checksum, applied_at = excluded.applied_at
             WHERE schema_migrations.checksum <> excluded.checksum",
        )
        .await?;
    if had_workspaces && history.len() < migration_count(&migrator) {
        record_migration(&mut transaction, &migrator).await?;
    }
    transaction.commit().await?;
    Ok(())
}

pub(super) fn allows_backup_recovery(error: &MigrateError) -> bool {
    match error {
        MigrateError::Execute(error) | MigrateError::ExecuteMigration(error, _) => error
            .as_database_error()
            .and_then(|error| error.code())
            .and_then(|code| code.parse::<i32>().ok())
            .is_some_and(|code| {
                matches!(
                    code & 0xff,
                    ffi::SQLITE_CORRUPT
                        | ffi::SQLITE_NOTADB
                        | ffi::SQLITE_SCHEMA
                        | ffi::SQLITE_ERROR
                        | ffi::SQLITE_CONSTRAINT
                )
            }),
        MigrateError::VersionMissing(_)
        | MigrateError::VersionMismatch(_)
        | MigrateError::Dirty(_) => true,
        _ => false,
    }
}
