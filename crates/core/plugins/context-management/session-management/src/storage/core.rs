//! SQLite 存储模块，保持单一职责。

#![allow(clippy::too_many_arguments)]

use super::*;
use crate::storage::migration;
use crate::storage::read_pool::{MAX_READ_CONNECTIONS, ReadPool};
use rusqlite::{Connection, ErrorCode, OpenFlags, TransactionBehavior};
use std::path::Path;
use std::sync::{Arc, Mutex, MutexGuard};

/// 每连接页缓存上限（KiB），约束空闲与负载期的 SQLite 缓存堆占用。
pub(super) const PAGE_CACHE_KIB: i64 = 256;

#[cfg(test)]
#[path = "../../tests/unit/storage/core/tests/write_contention.rs"]
mod write_contention_tests;

impl SqliteStore {
    /// 返回 SQLite 当前 UTC 时间，供服务生命周期记录采用一致的 RFC3339 格式。
    pub fn current_utc_timestamp(&self) -> StorageResult<String> {
        self.with_read_connection(|connection| {
            Ok(
                connection.query_row(
                    "SELECT strftime('%Y-%m-%dT%H:%M:%fZ', 'now')",
                    [],
                    |row| row.get(0),
                )?,
            )
        })
    }

    pub fn open_in_memory() -> StorageResult<Self> {
        let connection = migration::open_in_memory()?;
        let store = Self {
            runtime_health: None,
            readers: None,
            connection: Arc::new(Mutex::new(connection)),
            snapshot_thresholds: Default::default(),
            snapshot_commit_notifier: None,
            write_observer: None,
            queue_limit: QUEUE_LIMIT,
            fact_delivery: Default::default(),
        };
        store.initialize()?;
        Ok(store)
    }

    pub fn open(path: impl AsRef<Path>) -> StorageResult<Self> {
        Self::open_with_read_connections(path, MAX_READ_CONNECTIONS)
    }

    /// 文件库使用单一写连接和按需打开的只读连接。数量在装配时固定。
    pub fn open_with_read_connections(path: impl AsRef<Path>, limit: usize) -> StorageResult<Self> {
        Self::open_file(path.as_ref(), limit, OpenFlags::default())
    }

    /// 已有主库被外部移走时，文件打开不能回退为创建空数据库。
    pub fn open_existing_with_read_connections(path: &Path, limit: usize) -> StorageResult<Self> {
        Self::open_file(
            path,
            limit,
            OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_NOFOLLOW,
        )
    }

    fn open_file(path: &Path, limit: usize, flags: OpenFlags) -> StorageResult<Self> {
        if !(1..=MAX_READ_CONNECTIONS).contains(&limit) {
            return Err(StorageError::InvalidReadConnectionLimit);
        }
        let mut connection = Connection::open_with_flags(path, flags)?;
        let main_path = connection
            .path()
            .filter(|name| !name.is_empty())
            .map(Path::new)
            .map(std::path::absolute)
            .transpose()
            .map_err(|_| StorageError::ReadDatabaseIdentity)?;
        migration::initialize(&mut connection, main_path.as_deref())?;
        let mut store = Self {
            runtime_health: None,
            readers: None,
            connection: Arc::new(Mutex::new(connection)),
            snapshot_thresholds: Default::default(),
            snapshot_commit_notifier: None,
            write_observer: None,
            queue_limit: QUEUE_LIMIT,
            fact_delivery: Default::default(),
        };
        store.initialize()?;
        // 内存和 SQLite 临时库没有可供第二个连接打开的持久文件。
        store.readers = main_path
            .map(|path| ReadPool::new(&path, limit).map(Arc::new))
            .transpose()?;
        Ok(store)
    }

    /// 应用装配时设置队列上限，不修改已持久化的队列。
    pub fn with_queue_limit(mut self, queue_limit: usize) -> StorageResult<Self> {
        let normalized = i64::try_from(queue_limit).map_err(|_| StorageError::InvalidQueueLimit)?;
        if !(1..=QUEUE_LIMIT).contains(&normalized) {
            return Err(StorageError::InvalidQueueLimit);
        }
        self.queue_limit = normalized;
        Ok(self)
    }

    pub fn queue_limit(&self) -> usize {
        self.queue_limit as usize
    }

    pub(super) fn with_connection<T>(
        &self,
        f: impl FnOnce(&Connection) -> StorageResult<T>,
    ) -> StorageResult<T> {
        let guard = self.idle_writer()?;
        self.require_runtime_writable()?;
        self.observe_runtime_result(f(&guard))
    }

    fn idle_writer(&self) -> StorageResult<MutexGuard<'_, Connection>> {
        let guard = self.connection.lock().map_err(|_| StorageError::Poisoned)?;
        // 失败后遗留的事务可能仍能读取自己的未提交更新，不能用它查询持久回执。
        if !guard.is_autocommit() {
            return Err(StorageError::UnsettledTransaction);
        }
        Ok(guard)
    }

    pub(super) fn with_read_connection<T>(
        &self,
        f: impl FnOnce(&Connection) -> StorageResult<T>,
    ) -> StorageResult<T> {
        match &self.readers {
            Some(pool) => {
                self.observe_runtime_result(pool.read(None::<fn() -> bool>, |connection| {
                    // 查询结果有可能被读连接总时限覆盖，先记住已经观察到的主库故障。
                    self.observe_runtime_result(f(connection))
                }))
            }
            // 内存库和已绑定的只读备份副本沿用原始连接。
            None => {
                let guard = self.idle_writer()?;
                self.observe_runtime_result(f(&guard))
            }
        }
    }

    pub(super) fn with_read_transaction<T>(
        &self,
        f: impl FnOnce(&rusqlite::Transaction<'_>) -> StorageResult<T>,
    ) -> StorageResult<T> {
        self.with_read_connection(|connection| read_snapshot(connection, f))
    }

    pub(super) fn with_interruptible_read_transaction<T>(
        &self,
        interrupted: impl FnMut() -> bool + Send + 'static,
        f: impl FnOnce(&rusqlite::Transaction<'_>) -> StorageResult<T>,
    ) -> StorageResult<T> {
        if let Some(pool) = &self.readers {
            return self.observe_runtime_result(pool.read(Some(interrupted), |connection| {
                self.observe_runtime_result(read_snapshot(connection, f))
            }));
        }
        self.with_read_connection(|connection| {
            connection.progress_handler(1_024, Some(interrupted));
            let result = read_snapshot(connection, f);
            connection.progress_handler(0, None::<fn() -> bool>);
            result
        })
    }

    pub(super) fn with_transaction<T>(
        &self,
        f: impl FnOnce(&rusqlite::Transaction<'_>) -> StorageResult<T>,
    ) -> StorageResult<T> {
        self.observe_write_transaction(|| {
            let mut guard = self.idle_writer()?;
            self.require_runtime_writable()?;
            let result = guard
                .transaction()
                .map_err(StorageError::from)
                .and_then(|transaction| finish_transaction(&self.fact_delivery, transaction, f));
            let result = self.observe_runtime_result(result);
            let committed = result.is_ok();
            self.observe_snapshot_commit(guard, result, committed)
        })
    }

    /// 在任何读取前等待写锁，避免 DEFERRED 事务升级时跳过 SQLite 的有限等待。
    pub(super) fn with_immediate_write_transaction<T>(
        &self,
        f: impl FnOnce(&rusqlite::Transaction<'_>) -> StorageResult<T>,
    ) -> StorageResult<T> {
        self.observe_write_transaction(|| {
            let mut guard = self.idle_writer()?;
            self.require_runtime_writable()?;
            let result = self.observe_runtime_result(immediate_write_transaction(
                &self.fact_delivery,
                &mut guard,
                f,
            ));
            let committed = result.is_ok();
            self.observe_snapshot_commit(guard, result, committed)
        })
    }

    /// 调用意图用 FULL 提交。系统突然断电时，已派发的外部操作仍有持久占位供对账。
    pub(super) fn with_durable_transaction<T>(
        &self,
        f: impl FnOnce(&rusqlite::Transaction<'_>) -> StorageResult<T>,
    ) -> StorageResult<T> {
        self.with_full_sync(|connection| {
            finish_transaction(&self.fact_delivery, connection.transaction()?, f)
        })
    }

    pub(super) fn with_durable_immediate_write_transaction<T>(
        &self,
        f: impl FnOnce(&rusqlite::Transaction<'_>) -> StorageResult<T>,
    ) -> StorageResult<T> {
        self.with_full_sync(|connection| {
            immediate_write_transaction(&self.fact_delivery, connection, f)
        })
    }

    fn with_full_sync<T>(
        &self,
        execute: impl FnOnce(&mut Connection) -> StorageResult<T>,
    ) -> StorageResult<T> {
        self.observe_write_transaction(|| {
            let mut guard = self.idle_writer()?;
            self.require_runtime_writable()?;
            let mut committed = false;
            let result = (|| {
                let original =
                    guard.pragma_query_value(None, "synchronous", |row| row.get::<_, i64>(0))?;
                if original < 2 {
                    guard.pragma_update(None, "synchronous", "FULL")?;
                }
                let result = execute(&mut guard);
                committed = result.is_ok();
                let restore = if original < 2 {
                    guard.pragma_update(None, "synchronous", original)
                } else {
                    Ok(())
                };
                // COMMIT 已成功时仍报告 pragma 恢复错误，禁止映射为写锁冲突。
                let value = result?;
                restore?;
                Ok(value)
            })();
            self.observe_snapshot_commit(guard, self.observe_runtime_result(result), committed)
        })
    }

    fn initialize(&self) -> StorageResult<()> {
        // WAL 提供崩溃恢复和读写并发基础，外键约束防止孤立领域记录。
        self.with_connection(|connection| {
            connection.pragma_update(None, "foreign_keys", true)?;
            connection.pragma_update(None, "busy_timeout", 5_000_i64)?;
            connection.pragma_update(None, "journal_mode", "WAL")?;
            connection.pragma_update(None, "synchronous", "NORMAL")?;
            connection.pragma_update(None, "cache_size", -PAGE_CACHE_KIB)?;
            Ok(())
        })
    }
}

fn finish_transaction<T>(
    delivery: &super::events::FactDelivery,
    transaction: rusqlite::Transaction<'_>,
    f: impl FnOnce(&rusqlite::Transaction<'_>) -> StorageResult<T>,
) -> StorageResult<T> {
    let value = match f(&transaction) {
        Ok(value) => value,
        Err(error) => {
            delivery.settle(false);
            return Err(error);
        }
    };
    match transaction.commit() {
        Ok(()) => {
            delivery.settle(true);
            Ok(value)
        }
        Err(error) => {
            delivery.settle(false);
            Err(error.into())
        }
    }
}

fn immediate_write_transaction<T>(
    delivery: &super::events::FactDelivery,
    connection: &mut Connection,
    f: impl FnOnce(&rusqlite::Transaction<'_>) -> StorageResult<T>,
) -> StorageResult<T> {
    let transaction = connection
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(|error| {
            if is_lock_contention(&error) {
                return StorageError::WriteContention;
            }
            error.into()
        })?;
    let value = match f(&transaction) {
        Err(StorageError::Sqlite(error)) if is_lock_contention(&error) => {
            // 回调可能已修改多张表，必须证明回滚成功后才能建议重放命令。
            delivery.settle(false);
            return if transaction.rollback().is_ok() {
                Err(StorageError::WriteContention)
            } else {
                Err(error.into())
            };
        }
        Err(error) => {
            delivery.settle(false);
            return Err(error);
        }
        Ok(value) => value,
    };
    // COMMIT 的错误在通用层无法证明最终结果。保留原错误供上层保守处理。
    match transaction.commit() {
        Ok(()) => {
            delivery.settle(true);
            Ok(value)
        }
        Err(error) => {
            delivery.settle(false);
            Err(error.into())
        }
    }
}

pub(super) fn is_lock_contention(error: &rusqlite::Error) -> bool {
    matches!(error, rusqlite::Error::SqliteFailure(cause, _)
        if matches!(cause.code, ErrorCode::DatabaseBusy | ErrorCode::DatabaseLocked))
}

pub(super) fn read_snapshot<T>(
    connection: &Connection,
    query: impl FnOnce(&rusqlite::Transaction<'_>) -> StorageResult<T>,
) -> StorageResult<T> {
    // 出借期间只有该调用拥有连接，多条查询沿用同一次 SQLite 快照。
    let transaction = connection.unchecked_transaction()?;
    let result = query(&transaction)?;
    transaction.commit()?;
    Ok(result)
}
