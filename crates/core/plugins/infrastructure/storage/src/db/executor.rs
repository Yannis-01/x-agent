use std::{
    path::PathBuf,
    sync::{Arc, Mutex},
    time::Duration,
};

use agent_runtime_activity::{DetachedWritePermit, DetachedWrites};
use rusqlite::{Connection, OpenFlags};
use storage_contracts::storage::{DatabaseHandle, StorageError, StorageStage};
use tokio::sync::{mpsc, oneshot, watch};

use super::{DatabaseLease, db_error, invalid, lost};
use crate::{
    SqliteJournalMode, StorageConfig,
    resource::{OperationGate, ResourceEntry, WorkerSlot, lock, platform::BoundTarget},
};

type Job = Box<dyn FnOnce(&Connection, bool) -> bool + Send>;
type Opening = oneshot::Receiver<Result<(), StorageError>>;

#[cfg(test)]
#[path = "../../tests/unit/db/executor.rs"]
mod tests;

pub(super) struct Worker {
    state: Mutex<Control>,
    done: watch::Receiver<bool>,
    entry: Arc<ResourceEntry>,
    gate: Arc<OperationGate>,
}

struct Control {
    commands: Option<mpsc::UnboundedSender<Job>>,
    borrows: usize,
}

impl Worker {
    pub(super) fn start(
        target: BoundTarget,
        path: PathBuf,
        config: StorageConfig,
        slot: WorkerSlot,
        gate: Arc<OperationGate>,
        entry: Arc<ResourceEntry>,
    ) -> Result<(Arc<Self>, Opening), StorageError> {
        let (commands, receiver) = mpsc::unbounded_channel();
        let (ready, opened) = oneshot::channel();
        let (complete, done) = watch::channel(false);
        std::thread::Builder::new()
            .name("codeagent-storage-sqlite".into())
            .spawn(move || {
                let db = open(&target, path, &config);
                let prepared = db.and_then(|db| Ok((db, slot.opened()?)));
                match prepared {
                    Ok((db, mut slot)) => {
                        let _ = ready.send(Ok(()));
                        run(db, receiver, &mut slot);
                        slot.finish_close();
                    }
                    Err(error) => {
                        let _ = ready.send(Err(error));
                    }
                }
                complete.send_replace(true);
            })
            .map_err(|source| StorageError::Io {
                stage: StorageStage::Open,
                source,
                rolled_back: false,
            })?;
        Ok((
            Arc::new(Self {
                state: Mutex::new(Control {
                    commands: Some(commands),
                    borrows: 0,
                }),
                done,
                entry,
                gate,
            }),
            opened,
        ))
    }

    pub(super) fn borrow(
        self: &Arc<Self>,
        config: StorageConfig,
    ) -> Result<DatabaseHandle, StorageError> {
        self.gate.check_open()?;
        let mut state = lock(&self.state);
        if state.commands.is_none() || *self.done.borrow() {
            return Err(StorageError::ResourceBusy);
        }
        state.borrows = state
            .borrows
            .checked_add(1)
            .ok_or(StorageError::ResourceLimit("database borrows"))?;
        Ok(DatabaseHandle::new(Arc::new(DatabaseLease {
            config,
            activity: DetachedWrites::default(),
            worker: Mutex::new(super::BorrowState::Open(self.clone())),
        })))
    }

    pub(super) fn submit<T: Send + 'static>(
        &self,
        bytes: usize,
        borrow: DetachedWritePermit,
        action: impl FnOnce(&Connection) -> Result<T, StorageError> + Send + 'static,
    ) -> Result<oneshot::Receiver<Result<T, StorageError>>, StorageError> {
        let state = lock(&self.state);
        let sender = state.commands.as_ref().ok_or(StorageError::Closed)?;
        let permit = self.gate.admit(&self.entry, bytes)?;
        let (reply, result) = oneshot::channel();
        sender
            .send(Box::new(move |connection, faulted| {
                let outcome = if faulted {
                    Err(StorageError::ResourceFaulted)
                } else {
                    action(connection)
                };
                let unknown = matches!(outcome, Err(StorageError::UnknownState { .. }));
                drop((permit, borrow));
                let _ = reply.send(outcome);
                unknown
            }))
            .map_err(|_| StorageError::ResourceFaulted)?;
        Ok(result)
    }

    pub(super) fn release_borrow(&self) -> bool {
        let mut state = lock(&self.state);
        state.borrows = state.borrows.saturating_sub(1);
        if state.borrows == 0 {
            state.commands.take();
            return true;
        }
        false
    }

    pub(super) async fn drain(&self) -> Result<(), StorageError> {
        lock(&self.state).commands.take();
        wait_closed(self.completion()).await
    }

    pub(super) fn completion(&self) -> watch::Receiver<bool> {
        self.done.clone()
    }
}

pub(super) async fn wait_closed(mut done: watch::Receiver<bool>) -> Result<(), StorageError> {
    if *done.borrow() {
        return Ok(());
    }
    done.wait_for(|done| *done)
        .await
        .map_err(|error| lost(StorageStage::Close, error))?;
    Ok(())
}

fn run(db: Connection, mut receiver: mpsc::UnboundedReceiver<Job>, slot: &mut WorkerSlot) {
    let mut faulted = false;
    while let Some(job) = receiver.blocking_recv() {
        if job(&db, faulted) {
            faulted = true;
            slot.fault();
        }
    }
    drop(db);
}

fn open(
    target: &BoundTarget,
    path: PathBuf,
    config: &StorageConfig,
) -> Result<Connection, StorageError> {
    target.validate_sqlite()?;
    let flags = OpenFlags::SQLITE_OPEN_READ_WRITE
        | OpenFlags::SQLITE_OPEN_CREATE
        | OpenFlags::SQLITE_OPEN_NO_MUTEX
        | OpenFlags::SQLITE_OPEN_NOFOLLOW;
    let db = Connection::open_with_flags(path, flags)
        .map_err(|error| db_error(StorageStage::Open, error))?;
    db.busy_timeout(Duration::from_millis(config.sqlite_busy_timeout_ms))
        .map_err(|error| db_error(StorageStage::Open, error))?;
    target.validate_sqlite()?;
    let journal = match config.sqlite_journal_mode {
        SqliteJournalMode::Wal => "WAL",
        SqliteJournalMode::Delete => "DELETE",
        SqliteJournalMode::Truncate => "TRUNCATE",
        SqliteJournalMode::Persist => "PERSIST",
    };
    let applied: String = db
        .pragma_update_and_check(None, "journal_mode", journal, |row| row.get(0))
        .map_err(|error| db_error(StorageStage::Open, error))?;
    db.execute_batch(&format!(
        "PRAGMA foreign_keys=ON; PRAGMA synchronous=FULL; PRAGMA trusted_schema=OFF; PRAGMA cache_size=-{};",
        config.sqlite_cache_size_kib
    ))
    .map_err(|error| db_error(StorageStage::Open, error))?;
    let keys: bool = db
        .pragma_query_value(None, "foreign_keys", |row| row.get(0))
        .map_err(|error| db_error(StorageStage::Open, error))?;
    let sync: u8 = db
        .pragma_query_value(None, "synchronous", |row| row.get(0))
        .map_err(|error| db_error(StorageStage::Open, error))?;
    let cache: i64 = db
        .pragma_query_value(None, "cache_size", |row| row.get(0))
        .map_err(|error| db_error(StorageStage::Open, error))?;
    if !applied.eq_ignore_ascii_case(journal)
        || !keys
        || sync != 2
        || cache != -i64::from(config.sqlite_cache_size_kib)
    {
        return Err(invalid(
            "SQLite did not apply the required durability configuration",
        ));
    }
    target.validate_sqlite()?;
    Ok(db)
}
