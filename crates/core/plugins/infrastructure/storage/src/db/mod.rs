mod executor;
mod query;
mod transaction;

use std::{
    collections::HashMap,
    path::PathBuf,
    sync::{Arc, Mutex, Weak},
};

use agent_runtime_activity::DetachedWrites;
use rusqlite::Connection;
use storage_contracts::storage::*;
use tokio::sync::Semaphore;
use tokio::sync::watch;

use self::executor::Worker;
use crate::{
    StorageConfig,
    resource::{Medium, OperationGate, ResourceKey, ResourceRegistry, lock, platform::BoundTarget},
};

/// 提供本地结构化数据存储的 SQLite 后端。
pub struct LocalSqliteBackend {
    config: StorageConfig,
    registry: Arc<ResourceRegistry>,
    gate: Arc<OperationGate>,
    workers: Mutex<HashMap<ResourceKey, WorkerEntry>>,
    binding: Arc<Semaphore>,
}

struct WorkerEntry {
    worker: Weak<Worker>,
    done: watch::Receiver<bool>,
}

impl LocalSqliteBackend {
    /// 创建拥有独立接纳与排空范围的 SQLite 后端。
    pub fn new(config: StorageConfig) -> Result<Self, StorageError> {
        config.validate()?;
        let registry = ResourceRegistry::new();
        let gate = OperationGate::new(&config);
        Ok(Self::with_scope(config, registry, gate))
    }

    pub(crate) fn with_scope(
        config: StorageConfig,
        registry: Arc<ResourceRegistry>,
        gate: Arc<OperationGate>,
    ) -> Self {
        let binding = Arc::new(Semaphore::new(
            config
                .max_pending_operations_per_resource
                .min(Semaphore::MAX_PERMITS),
        ));
        Self {
            config,
            registry,
            gate,
            workers: Mutex::new(HashMap::new()),
            binding,
        }
    }

    /// 停止接纳，排空已接纳的数据库命令，并关闭仍打开的连接。
    pub async fn close_and_drain(&self) -> Result<(), StorageError> {
        self.gate.close_and_drain().await;
        let mut failure = None;
        loop {
            let next = lock(&self.workers)
                .iter()
                .next()
                .map(|(key, worker)| (key.clone(), worker.worker.upgrade(), worker.done.clone()));
            let Some((key, worker, done)) = next else {
                break;
            };
            let result = match worker {
                Some(worker) => worker.drain().await,
                None => executor::wait_closed(done).await,
            };
            if let Err(error) = result {
                failure.get_or_insert(error);
            }
            lock(&self.workers).remove(&key);
        }
        failure.map_or(Ok(()), Err)
    }
}

impl DatabaseOpener for LocalSqliteBackend {
    fn open_database(&self, path: PathBuf) -> StorageFuture<'_, DatabaseHandle> {
        Box::pin(async move {
            self.gate.check_open()?;
            let binding = self
                .binding
                .clone()
                .try_acquire_owned()
                .map_err(|_| StorageError::ResourceLimit("pending SQLite path bindings"))?;
            let (target, key, path, _binding) = tokio::task::spawn_blocking(move || {
                let target = BoundTarget::open(path.clone())?;
                let key = target.key(Medium::Database)?;
                Ok::<_, StorageError>((target, key, path, binding))
            })
            .await
            .map_err(|error| lost(StorageStage::Open, error))??;
            let entry = self.registry.acquire(key.clone())?;
            let _opening = entry.open_lock.lock().await;
            let (worker, ready) = {
                let mut workers = lock(&self.workers);
                if let Some(worker) = workers.get(&key).and_then(|entry| entry.worker.upgrade()) {
                    return worker.borrow(self.config.clone());
                }
                workers.retain(|_, entry| !*entry.done.borrow());
                workers
                    .try_reserve(1)
                    .map_err(|_| StorageError::ResourceLimit("SQLite worker registry"))?;
                let slot = self.gate.begin_open(&entry)?;
                let (worker, ready) = Worker::start(
                    target,
                    path,
                    self.config.clone(),
                    slot,
                    self.gate.clone(),
                    entry.clone(),
                )?;
                workers.insert(
                    key,
                    WorkerEntry {
                        worker: Arc::downgrade(&worker),
                        done: worker.completion(),
                    },
                );
                (worker, ready)
            };
            ready
                .await
                .map_err(|error| lost(StorageStage::Open, error))??;
            worker.borrow(self.config.clone())
        })
    }
}

struct DatabaseLease {
    config: StorageConfig,
    activity: DetachedWrites,
    worker: Mutex<BorrowState>,
}

enum BorrowState {
    Open(Arc<Worker>),
    Closing(watch::Receiver<bool>),
    Closed,
}

impl DatabaseLease {
    async fn command<T: Send + 'static>(
        &self,
        bytes: usize,
        action: impl FnOnce(&Connection) -> Result<T, StorageError> + Send + 'static,
    ) -> Result<T, StorageError> {
        let result = {
            let worker = lock(&self.worker);
            let BorrowState::Open(worker) = &*worker else {
                return Err(StorageError::Closed);
            };
            let borrow = self.activity.admit().ok_or(StorageError::Closed)?;
            worker.submit(bytes, borrow, action)?
        };
        result
            .await
            .map_err(|error| lost(StorageStage::Write, error))?
    }
}

impl Drop for DatabaseLease {
    fn drop(&mut self) {
        let state = std::mem::replace(&mut *lock(&self.worker), BorrowState::Closed);
        if let BorrowState::Open(worker) = state {
            worker.release_borrow();
        }
    }
}

impl DatabaseBackend for DatabaseLease {
    fn db_ensure_schema(&self, schema: DbSchema) -> StorageFuture<'_, ()> {
        Box::pin(async move {
            let mut bytes = 0usize;
            for table in &schema.tables {
                add(&mut bytes, table.name.len())?;
                for column in &table.columns {
                    add(&mut bytes, column.name.len())?;
                }
                for key in &table.primary_key {
                    add(&mut bytes, key.len())?;
                }
                for index in &table.indexes {
                    add(&mut bytes, index.name.len())?;
                    for column in &index.columns {
                        add(&mut bytes, column.len())?;
                    }
                }
            }
            let max_items = self.config.max_schema_items;
            self.command(bytes, move |db| {
                transaction::ensure_schema(db, &schema, max_items)
            })
            .await
        })
    }

    fn db_insert(&self, table: String, record: DbRecord) -> StorageFuture<'_, ()> {
        Box::pin(async move {
            let mut bytes = table.len();
            record_size(&mut bytes, &record)?;
            self.command(bytes, move |db| {
                transaction::run(db, |db| query::insert(db, &table, &record).map(|_| ()))
            })
            .await
        })
    }

    fn db_upsert(&self, table: String, record: DbRecord) -> StorageFuture<'_, u64> {
        Box::pin(async move {
            let mut bytes = table.len();
            record_size(&mut bytes, &record)?;
            self.command(bytes, move |db| {
                transaction::run(db, |db| query::upsert(db, &table, &record))
            })
            .await
        })
    }

    fn db_query(&self, table: String, filter: DbFilter) -> StorageFuture<'_, Vec<DbRecord>> {
        Box::pin(async move {
            let mut bytes = table.len();
            filter_size(&mut bytes, &filter)?;
            let (rows, results) = (self.config.max_query_rows, self.config.max_read_bytes);
            self.command(bytes, move |db| {
                query::query(db, &table, &filter, rows, results)
            })
            .await
        })
    }

    fn db_count(&self, table: String, filter: DbFilter) -> StorageFuture<'_, u64> {
        Box::pin(async move {
            let mut bytes = table.len();
            filter_size(&mut bytes, &filter)?;
            self.command(bytes, move |db| query::count(db, &table, &filter))
                .await
        })
    }

    fn db_update(
        &self,
        table: String,
        filter: DbFilter,
        changes: DbRecord,
    ) -> StorageFuture<'_, u64> {
        Box::pin(async move {
            let mut bytes = table.len();
            filter_size(&mut bytes, &filter)?;
            record_size(&mut bytes, &changes)?;
            self.command(bytes, move |db| {
                transaction::run(db, |db| query::update(db, &table, &filter, &changes))
            })
            .await
        })
    }

    fn db_update_atomic(
        &self,
        table: String,
        key: DbFilter,
        update: RecordUpdater,
    ) -> StorageFuture<'_, DbRecord> {
        Box::pin(async move {
            let mut bytes = table.len();
            filter_size(&mut bytes, &key)?;
            let limit = self.config.max_read_bytes;
            self.command(bytes, move |db| {
                transaction::update_atomic(db, &table, &key, update, limit)
            })
            .await
        })
    }

    fn db_delete(&self, table: String, filter: DbFilter) -> StorageFuture<'_, u64> {
        Box::pin(async move {
            let mut bytes = table.len();
            filter_size(&mut bytes, &filter)?;
            self.command(bytes, move |db| {
                transaction::run(db, |db| query::delete(db, &table, &filter))
            })
            .await
        })
    }

    fn db_transaction(&self, operations: Vec<DbWriteOperation>) -> StorageFuture<'_, Vec<u64>> {
        Box::pin(async move {
            if operations.is_empty() {
                return Err(invalid("transaction has no operations"));
            }
            if operations.len() > self.config.max_transaction_operations {
                return Err(StorageError::ResourceLimit("SQLite transaction operations"));
            }
            let mut bytes = 0;
            for operation in &operations {
                match operation {
                    DbWriteOperation::Insert { table, record }
                    | DbWriteOperation::Upsert { table, record } => {
                        add(&mut bytes, table.len())?;
                        record_size(&mut bytes, record)?;
                    }
                    DbWriteOperation::Update {
                        table,
                        filter,
                        changes,
                    } => {
                        add(&mut bytes, table.len())?;
                        filter_size(&mut bytes, filter)?;
                        record_size(&mut bytes, changes)?;
                    }
                    DbWriteOperation::Delete { table, filter } => {
                        add(&mut bytes, table.len())?;
                        filter_size(&mut bytes, filter)?;
                    }
                }
            }
            if operations
                .len()
                .checked_mul(size_of::<u64>())
                .is_none_or(|size| size > self.config.max_read_bytes)
            {
                return Err(StorageError::ResourceLimit("SQLite transaction results"));
            }
            self.command(bytes, move |db| {
                transaction::execute_transaction(db, &operations)
            })
            .await
        })
    }

    fn close(&self) -> StorageFuture<'_, ()> {
        Box::pin(async move {
            self.activity.close_and_drain().await;
            let done = {
                let mut state = lock(&self.worker);
                if let BorrowState::Open(worker) = &*state {
                    if worker.release_borrow() {
                        *state = BorrowState::Closing(worker.completion());
                    } else {
                        *state = BorrowState::Closed;
                    }
                }
                match &*state {
                    BorrowState::Closing(done) => Some(done.clone()),
                    _ => None,
                }
            };
            if let Some(done) = done {
                executor::wait_closed(done).await?;
                *lock(&self.worker) = BorrowState::Closed;
            }
            Ok(())
        })
    }
}

fn add(total: &mut usize, size: usize) -> Result<(), StorageError> {
    *total = total
        .checked_add(size)
        .ok_or(StorageError::ResourceLimit("SQLite request bytes"))?;
    Ok(())
}

fn value_size(value: &DbValue) -> usize {
    match value {
        DbValue::Null => 1,
        DbValue::Integer(_) | DbValue::Real(_) => 8,
        DbValue::Text(value) => value.len(),
        DbValue::Blob(value) => value.len(),
    }
}

fn record_size(total: &mut usize, record: &DbRecord) -> Result<(), StorageError> {
    for (field, value) in record {
        add(total, field.len())?;
        add(total, value_size(value))?;
    }
    Ok(())
}

fn filter_size(total: &mut usize, filter: &DbFilter) -> Result<(), StorageError> {
    for (field, value) in &filter.eq {
        add(total, field.len())?;
        add(total, value_size(value))?;
    }
    if let Some((field, _)) = &filter.order_by {
        add(total, field.len())?;
    }
    Ok(())
}

fn invalid(message: &str) -> StorageError {
    StorageError::InvalidQuery(message.into())
}

fn db_error(stage: StorageStage, error: rusqlite::Error) -> StorageError {
    match error.sqlite_error_code() {
        Some(rusqlite::ErrorCode::DatabaseBusy | rusqlite::ErrorCode::DatabaseLocked) => {
            StorageError::ResourceBusy
        }
        Some(rusqlite::ErrorCode::ConstraintViolation) => StorageError::Conflict(error.to_string()),
        _ => StorageError::Db {
            stage,
            source: Box::new(error),
        },
    }
}

fn lost(
    stage: StorageStage,
    error: impl std::error::Error + Send + Sync + 'static,
) -> StorageError {
    StorageError::UnknownState {
        stage,
        source: Box::new(error),
        recovery: None,
    }
}
