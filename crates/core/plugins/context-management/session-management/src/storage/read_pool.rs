//! 文件库的有界 SQLite 只读连接池。

use crate::storage::{StorageError, StorageResult};
use rusqlite::{Connection, OpenFlags};
use std::{
    path::{Path, PathBuf},
    sync::{Condvar, Mutex},
    time::{Duration, Instant},
};

mod identity;
use identity::FileIdentity;

pub(super) const MAX_READ_CONNECTIONS: usize = 8;
const READ_TIMEOUT: Duration = Duration::from_secs(5);
const IDLE_TIMEOUT: Duration = Duration::from_secs(60);
const CANCELLATION_INTERVAL: Duration = Duration::from_millis(10);

pub(super) struct ReadPool {
    path: PathBuf,
    identity: FileIdentity,
    limit: usize,
    state: Mutex<PoolState>,
    available: Condvar,
}

#[derive(Default)]
struct PoolState {
    idle: Vec<(Instant, Connection)>,
    leased: usize,
}

struct Lease<'a> {
    pool: &'a ReadPool,
    connection: Option<Connection>,
}

impl ReadPool {
    pub(super) fn new(path: &Path, limit: usize) -> StorageResult<Self> {
        let identity = FileIdentity::read(path)?;
        Ok(Self {
            path: path.to_owned(),
            identity,
            limit,
            state: Mutex::new(PoolState::default()),
            available: Condvar::new(),
        })
    }

    pub(super) fn read<T, F>(
        &self,
        mut interrupted: Option<F>,
        query: impl FnOnce(&Connection) -> StorageResult<T>,
    ) -> StorageResult<T>
    where
        F: FnMut() -> bool + Send + 'static,
    {
        let deadline = Instant::now() + READ_TIMEOUT;
        let mut lease = self.checkout(deadline, &mut interrupted)?;
        if lease.connection.is_none() {
            lease.connection = Some(self.open_connection()?);
        } else if let Err(error) = self.check_identity() {
            lease.connection.take();
            return Err(error);
        }
        let connection = lease.connection.as_ref().expect("已分配读连接");
        let remaining = deadline
            .checked_duration_since(Instant::now())
            .filter(|remaining| !remaining.is_zero())
            .ok_or(StorageError::ReadTimeout)?;
        connection.busy_timeout(remaining)?;
        connection.progress_handler(
            1_024,
            Some(move || {
                Instant::now() >= deadline || interrupted.as_mut().is_some_and(|check| check())
            }),
        );
        let result = query(connection);
        if Instant::now() >= deadline {
            return Err(StorageError::ReadTimeout);
        }
        result
    }

    fn checkout<F>(
        &self,
        deadline: Instant,
        interrupted: &mut Option<F>,
    ) -> StorageResult<Lease<'_>>
    where
        F: FnMut() -> bool,
    {
        let mut state = self.state.lock().map_err(|_| StorageError::Poisoned)?;
        loop {
            let now = Instant::now();
            let remaining = deadline
                .checked_duration_since(now)
                .filter(|remaining| !remaining.is_zero())
                .ok_or(StorageError::ReadTimeout)?;
            if state.leased < self.limit {
                state
                    .idle
                    .retain(|(since, _)| now.duration_since(*since) < IDLE_TIMEOUT);
                state.leased += 1;
                return Ok(Lease {
                    pool: self,
                    connection: state.idle.pop().map(|(_, connection)| connection),
                });
            }
            let wait = if interrupted.is_some() {
                remaining.min(CANCELLATION_INTERVAL)
            } else {
                remaining
            };
            (state, _) = self
                .available
                .wait_timeout(state, wait)
                .map_err(|_| StorageError::Poisoned)?;
            // 上层取消条件可以执行任意代码。释放池锁后再调用，其他查询可继续归还租约。
            if let Some(check) = interrupted.as_mut() {
                drop(state);
                if check() {
                    return Err(rusqlite::Error::SqliteFailure(
                        rusqlite::ffi::Error::new(rusqlite::ffi::SQLITE_INTERRUPT),
                        None,
                    )
                    .into());
                }
                state = self.state.lock().map_err(|_| StorageError::Poisoned)?;
            }
        }
    }

    fn open_connection(&self) -> StorageResult<Connection> {
        self.check_identity()?;
        let connection = Connection::open_with_flags(
            &self.path,
            OpenFlags::SQLITE_OPEN_READ_ONLY
                | OpenFlags::SQLITE_OPEN_NOFOLLOW
                | OpenFlags::SQLITE_OPEN_PRIVATE_CACHE,
        )?;
        self.check_identity()?;
        // 只读打开保护数据库文件。query_only 同时禁止查询入口在临时库中写入。
        connection.pragma_update(None, "query_only", true)?;
        connection.pragma_update(None, "foreign_keys", true)?;
        connection.pragma_update(None, "cache_size", -super::core::PAGE_CACHE_KIB)?;
        Ok(connection)
    }

    fn check_identity(&self) -> StorageResult<()> {
        let current = FileIdentity::read(&self.path)?;
        if current != self.identity {
            return Err(StorageError::ReadDatabaseIdentity);
        }
        Ok(())
    }
}

impl Drop for Lease<'_> {
    fn drop(&mut self) {
        let reusable = self.connection.take().filter(|connection| {
            // 恐慌或未结束的读事务使连接退出池，普通 SQL 取消不影响复用。
            !std::thread::panicking() && connection.is_autocommit()
        });
        if let Some(connection) = &reusable {
            connection.progress_handler(0, None::<fn() -> bool>);
        }
        if let Ok(mut state) = self.pool.state.lock() {
            state.leased -= 1;
            if let Some(connection) = reusable {
                state.idle.push((Instant::now(), connection));
            }
        }
        self.pool.available.notify_one();
    }
}

#[cfg(test)]
#[path = "../../tests/unit/storage/read_pool/tests.rs"]
mod tests;
