mod reader;
mod recovery;
mod writer;

#[cfg(test)]
#[path = "../../tests/unit/jsonl/shutdown.rs"]
mod shutdown_tests;

use std::{
    collections::HashMap,
    fs::File,
    io::{self, Write},
    path::PathBuf,
    sync::{Arc, Mutex},
    time::Duration,
};

use serde_json::Value;
use storage_contracts::storage::{
    JsonlBackend, JsonlRepairReport, StorageError, StorageFuture, StorageStage,
};
use tokio::{sync::Semaphore, time::Instant};

use self::writer::{Writer, receipt, uncertain};
use crate::{
    StorageConfig,
    resource::{
        Medium, OperationGate, ResourceEntry, ResourceKey, ResourceRegistry, lock,
        platform::BoundTarget,
    },
};

/// 本地 JSONL 后端，每个目标文件只允许一个写入器持有租约。
pub struct LocalJsonlBackend {
    config: StorageConfig,
    registry: Arc<ResourceRegistry>,
    gate: Arc<OperationGate>,
    writers: Arc<Mutex<HashMap<ResourceKey, Arc<Writer>>>>,
    binding: Arc<Semaphore>,
}

impl LocalJsonlBackend {
    /// 创建拥有独立接纳与排空范围的本地 JSONL 后端。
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
            writers: Arc::new(Mutex::new(HashMap::new())),
            binding,
        }
    }

    /// 停止新操作，排空已接纳的追加请求，并释放全部写入租约。
    pub async fn close_and_drain(&self) -> Result<(), StorageError> {
        self.gate.close_admission();
        let mut failure = None;
        loop {
            let next = lock(&self.writers)
                .iter()
                .next()
                .map(|(key, writer)| (key.clone(), writer.clone()));
            let Some((key, writer)) = next else { break };
            if let Err(error) = writer.close().await {
                failure.get_or_insert(error);
            }
            lock(&self.writers).remove(&key);
        }
        self.gate.close_and_drain().await;
        failure.map_or(Ok(()), Err)
    }

    async fn bind(
        &self,
        path: PathBuf,
    ) -> Result<
        (
            Arc<BoundTarget>,
            ResourceKey,
            Arc<ResourceEntry>,
            tokio::sync::OwnedSemaphorePermit,
        ),
        StorageError,
    > {
        self.gate.check_open()?;
        let binding = self
            .binding
            .clone()
            .try_acquire_owned()
            .map_err(|_| StorageError::ResourceLimit("pending JSONL path bindings"))?;
        let (target, key, binding) = tokio::task::spawn_blocking(move || {
            let target = BoundTarget::open(path)?;
            let key = target.key(Medium::Jsonl)?;
            Ok::<_, StorageError>((Arc::new(target), key, binding))
        })
        .await
        .map_err(|error| uncertain(StorageStage::Open, error))??;
        let entry = self.registry.acquire(key.clone())?;
        Ok((target, key, entry, binding))
    }

    async fn obtain_writer(
        &self,
        target: Arc<BoundTarget>,
        entry: &Arc<ResourceEntry>,
        key: ResourceKey,
    ) -> Result<Arc<Writer>, StorageError> {
        if let Some(writer) = self.writer(&key) {
            return Ok(writer);
        }
        let wait = Duration::from_millis(self.config.jsonl_lock_timeout_ms);
        self.start_writer(target, entry, key, Some(wait)).await
    }

    async fn start_writer(
        &self,
        target: Arc<BoundTarget>,
        entry: &Arc<ResourceEntry>,
        key: ResourceKey,
        wait: Option<Duration>,
    ) -> Result<Arc<Writer>, StorageError> {
        let slot = self.gate.begin_open(entry)?;
        let lease = lock_writer(&target, wait).await?;
        // 启动执行任务前先为登记表预留空间。已有任务执行 I/O 时
        // 不会持有这把锁。
        let mut writers = lock(&self.writers);
        writers
            .try_reserve(1)
            .map_err(|_| StorageError::ResourceLimit("JSONL writer registry"))?;
        let writer = Arc::new(Writer::start(
            target,
            lease,
            slot.opened()?,
            entry.clone(),
            self.config.clone(),
        ));
        writers.insert(key, writer.clone());
        Ok(writer)
    }

    fn writer(&self, key: &ResourceKey) -> Option<Arc<Writer>> {
        lock(&self.writers).get(key).cloned()
    }
}

impl JsonlBackend for LocalJsonlBackend {
    fn append_jsonl(&self, path: PathBuf, entry: Value) -> StorageFuture<'_, ()> {
        Box::pin(async move {
            self.gate.check_open()?;
            let line = encode_line(&entry, self.config.max_jsonl_entry_bytes)?;
            drop(entry);
            let payload = self.gate.reserve_payload(line.len())?;
            let (target, key, entry, _binding) = self.bind(path).await?;
            let guard = entry.open_lock.lock().await;
            let writer = self.obtain_writer(target, &entry, key).await?;
            let response = writer.append(&self.gate, line, payload)?;
            drop((guard, _binding));
            receipt(response).await
        })
    }

    fn read_jsonl(
        &self,
        path: PathBuf,
        offset: u64,
        limit: usize,
    ) -> StorageFuture<'_, Vec<Value>> {
        Box::pin(async move {
            if limit > self.config.max_query_rows {
                return Err(StorageError::ResourceLimit("JSONL read records"));
            }
            let (target, key, entry, _binding) = self.bind(path).await?;
            let guard = entry.open_lock.clone().lock_owned().await;
            if let Some(writer) = self.writer(&key) {
                let response = writer.read(&self.gate, offset, limit)?;
                drop((guard, _binding));
                return receipt(response).await;
            }
            let permit = self.gate.admit(&entry, 0)?;
            let config = self.config.clone();
            tokio::task::spawn_blocking(move || {
                let result = reader::read_stable(&target, offset, limit, &config);
                drop((permit, guard, _binding));
                result
            })
            .await
            .map_err(|error| uncertain(StorageStage::Read, error))?
        })
    }

    fn flush_jsonl(&self, path: PathBuf) -> StorageFuture<'_, ()> {
        Box::pin(async move {
            let (_, key, entry, _binding) = self.bind(path).await?;
            let guard = entry.open_lock.lock().await;
            self.gate.check_open()?;
            let Some(writer) = self.writer(&key) else {
                return Ok(());
            };
            let response = writer.barrier(&self.gate)?;
            drop((guard, _binding));
            receipt(response).await
        })
    }

    fn close_jsonl(&self, path: PathBuf) -> StorageFuture<'_, ()> {
        Box::pin(async move {
            let (_, key, entry, binding) = self.bind(path).await?;
            let guard = entry.open_lock.clone().lock_owned().await;
            let Some(writer) = self.writer(&key) else {
                return Ok(());
            };
            // 关闭指令一旦送达，写入器就会自行退出。移除登记项的流程因此
            // 交给独立任务，并在其结束前继续持有同一路径的串行控制；
            // 调用方放弃等待不会让路径指向已经退出的写入器。
            let writers = self.writers.clone();
            let abandoned = key.clone();
            tokio::spawn(async move {
                let _serial = (guard, binding);
                let result = writer.close().await;
                lock(&writers).remove(&key);
                result
            })
            .await
            .map_err(|error| {
                lock(&self.writers).remove(&abandoned);
                uncertain(StorageStage::Close, error)
            })?
        })
    }

    fn repair_jsonl_tail(&self, path: PathBuf) -> StorageFuture<'_, JsonlRepairReport> {
        Box::pin(async move {
            let (target, key, entry, _binding) = self.bind(path).await?;
            let guard = entry.open_lock.clone().lock_owned().await;
            if self.writer(&key).is_some() {
                return Err(StorageError::ResourceBusy);
            }
            let writer = self.start_writer(target, &entry, key.clone(), None).await?;
            let response = writer.repair(&self.gate);
            let writers = self.writers.clone();
            tokio::spawn(async move {
                let _operation = (guard, _binding);
                let result = match response {
                    Ok(response) => receipt(response).await,
                    Err(error) => Err(error),
                };
                if matches!(result, Err(StorageError::UnknownState { .. })) {
                    return result;
                }
                let closed = writer.close().await;
                lock(&writers).remove(&key);
                result.and_then(|report| closed.map(|()| report))
            })
            .await
            .map_err(|error| uncertain(StorageStage::Repair, error))?
        })
    }
}

async fn lock_writer(
    target: &Arc<BoundTarget>,
    wait: Option<Duration>,
) -> Result<File, StorageError> {
    let deadline = wait.and_then(|wait| Instant::now().checked_add(wait));
    loop {
        let target = target.clone();
        let lock = tokio::task::spawn_blocking(move || target.try_writer_lock())
            .await
            .map_err(|error| uncertain(StorageStage::Open, error))??;
        if let Some(lease) = lock {
            return Ok(lease);
        }
        let Some(deadline) = deadline else {
            return Err(StorageError::ResourceBusy);
        };
        let now = Instant::now();
        if now >= deadline {
            return Err(StorageError::ResourceBusy);
        }
        tokio::time::sleep(
            deadline
                .saturating_duration_since(now)
                .min(Duration::from_millis(10)),
        )
        .await;
        if Instant::now() >= deadline {
            return Err(StorageError::ResourceBusy);
        }
    }
}

fn encode_line(entry: &Value, limit: usize) -> Result<Vec<u8>, StorageError> {
    struct Line {
        bytes: Vec<u8>,
        limit: usize,
        full: bool,
    }
    impl Write for Line {
        fn write(&mut self, data: &[u8]) -> io::Result<usize> {
            let size = self.bytes.len().checked_add(data.len());
            if size.is_none_or(|size| size > self.limit)
                || self.bytes.try_reserve(data.len()).is_err()
            {
                self.full = true;
                return Err(io::Error::other("JSONL line size limit reached"));
            }
            self.bytes.extend_from_slice(data);
            Ok(data.len())
        }

        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }
    let mut line = Line {
        bytes: Vec::new(),
        limit,
        full: false,
    };
    if let Err(source) = serde_json::to_writer(&mut line, entry) {
        return if line.full {
            Err(StorageError::ResourceLimit("JSONL append line size"))
        } else {
            Err(StorageError::Json { offset: 0, source })
        };
    }
    line.write_all(b"\n")
        .map_err(|_| StorageError::ResourceLimit("JSONL append line size"))?;
    // 读取与尾行恢复都按 serde_json 的默认递归上限解析。写入前用同一规则
    // 核验一次，避免追加成功回执之后，记录却无法再被读取。
    serde_json::from_slice::<Value>(&line.bytes)
        .map_err(|source| StorageError::Json { offset: 0, source })?;
    Ok(line.bytes)
}
