use std::{
    fs::File,
    io::{self, Read, Seek, SeekFrom, Write},
    path::PathBuf,
    sync::Arc,
};

use storage_contracts::storage::{FileBackend, StorageError, StorageFuture, StorageStage};
use tokio::sync::Semaphore;

use crate::{
    StorageConfig,
    resource::{Medium, OperationGate, ResourceRegistry, platform::BoundTarget},
};

#[cfg(test)]
#[path = "../tests/unit/file/stages.rs"]
mod tests;

/// 普通本地文件后端。
pub struct LocalFileBackend {
    config: StorageConfig,
    registry: Arc<ResourceRegistry>,
    gate: Arc<OperationGate>,
    binding: Arc<Semaphore>,
}

impl LocalFileBackend {
    /// 创建拥有独立接纳与排空范围的本地普通文件后端。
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
            binding,
        }
    }

    /// 停止接纳新操作，并等待已接纳操作全部完成。
    pub async fn close_and_drain(&self) {
        self.gate.close_and_drain().await;
    }

    async fn run<T: Send + 'static>(
        &self,
        path: PathBuf,
        bytes: usize,
        action: impl FnOnce(BoundTarget) -> Result<T, StorageError> + Send + 'static,
    ) -> Result<T, StorageError> {
        let payload = self.gate.reserve_payload(bytes)?;
        let binding = self
            .binding
            .clone()
            .try_acquire_owned()
            .map_err(|_| StorageError::ResourceLimit("pending path bindings"))?;
        let (target, key, binding, payload) = tokio::task::spawn_blocking(move || {
            let target = BoundTarget::open(path)?;
            let key = target.key(Medium::File)?;
            Ok::<_, StorageError>((target, key, binding, payload))
        })
        .await
        .map_err(|error| failure(StorageStage::Open, io::Error::other(error)))??;
        let entry = self.registry.acquire(key)?;
        let permit = self.gate.admit_reserved(&entry, payload)?;
        drop(binding);
        // 队列顺序凭证和配额现在均由执行任务持有。
        // 调用方丢弃 JoinHandle 不会取消这个执行任务。
        tokio::spawn(async move {
            let permit = permit.ready().await?;
            tokio::task::spawn_blocking(move || {
                let result = action(target);
                drop(permit);
                result
            })
            .await
            .map_err(worker_lost)?
        })
        .await
        .map_err(worker_lost)?
    }
}

impl FileBackend for LocalFileBackend {
    fn save_file(&self, path: PathBuf, data: Vec<u8>) -> StorageFuture<'_, u64> {
        Box::pin(async move {
            if data.len() > self.config.max_file_write_bytes {
                return Err(StorageError::ResourceLimit("ordinary file write size"));
            }
            self.run(path, data.len(), move |target| save_file(target, data))
                .await
        })
    }

    fn read_file(&self, path: PathBuf, offset: u64, limit: usize) -> StorageFuture<'_, Vec<u8>> {
        Box::pin(async move {
            if limit > self.config.max_read_bytes {
                return Err(StorageError::ResourceLimit("ordinary file read size"));
            }
            self.run(path, 0, move |target| read_file(target, offset, limit))
                .await
        })
    }

    fn delete_file(&self, path: PathBuf) -> StorageFuture<'_, ()> {
        Box::pin(async move {
            match self
                .run(path, 0, |target| {
                    if target.remove()? {
                        target.sync_directory()?;
                    }
                    Ok(())
                })
                .await
            {
                Err(StorageError::FileNotFound) => Ok(()),
                result => result,
            }
        })
    }

    fn file_exists(&self, path: PathBuf) -> StorageFuture<'_, bool> {
        Box::pin(async move {
            match self
                .run(path, 0, |target| target.read().map(|_| true))
                .await
            {
                Err(StorageError::FileNotFound) => Ok(false),
                result => result,
            }
        })
    }
}

fn save_file(target: BoundTarget, data: Vec<u8>) -> Result<u64, StorageError> {
    save_file_with(target, &data, prepare, BoundTarget::sync_namespace)
}

fn save_file_with(
    target: BoundTarget,
    data: &[u8],
    prepare: impl FnOnce(&mut File, &[u8]) -> Result<(), StorageError>,
    sync_namespace: impl FnOnce(&BoundTarget) -> io::Result<()>,
) -> Result<u64, StorageError> {
    target.validate_parent()?;
    let length = u64::try_from(data.len())
        .map_err(|_| StorageError::ResourceLimit("ordinary file write size"))?;
    match target.read() {
        Ok(_) | Err(StorageError::FileNotFound) => {}
        Err(error) => return Err(error),
    }
    let (name, mut temporary) = target.temporary()?;
    let publication = (|| {
        prepare(&mut temporary, data)?;
        target.replace(&name, &temporary)
    })();
    if let Err(error) = publication {
        // 发布成功后，临时目录项可能已经消失。只有绑定目录中的目录项
        // 仍指向本次临时文件句柄时，才删除这个目录项。
        return match target.discard(&name, &temporary) {
            Ok(()) | Err(StorageError::FileNotFound) => Err(error),
            Err(cleanup) => Err(StorageError::UnknownState {
                stage: StorageStage::Close,
                source: Box::new(error),
                recovery: Some(Box::new(cleanup)),
            }),
        };
    }
    sync_namespace(&target).map_err(|source| StorageError::UnknownState {
        stage: StorageStage::DirectorySync,
        source: Box::new(source),
        recovery: None,
    })?;
    Ok(length)
}

fn prepare(file: &mut File, data: &[u8]) -> Result<(), StorageError> {
    file.write_all(data)
        .map_err(|error| failure(StorageStage::Write, error))?;
    file.sync_all()
        .map_err(|error| failure(StorageStage::Sync, error))?;
    Ok(())
}

fn read_file(target: BoundTarget, offset: u64, limit: usize) -> Result<Vec<u8>, StorageError> {
    let mut file = target.read()?;
    let length = file
        .metadata()
        .map_err(|error| failure(StorageStage::Read, error))?
        .len();
    let limit =
        u64::try_from(limit).map_err(|_| StorageError::ResourceLimit("ordinary file read size"))?;
    let wanted = usize::try_from(limit.min(length.saturating_sub(offset)))
        .map_err(|_| StorageError::ResourceLimit("ordinary file read size"))?;
    if wanted == 0 {
        return Ok(Vec::new());
    }
    file.seek(SeekFrom::Start(offset))
        .map_err(|error| failure(StorageStage::Read, error))?;
    let mut bytes = Vec::new();
    bytes
        .try_reserve_exact(wanted)
        .map_err(|_| StorageError::ResourceLimit("ordinary file read buffer"))?;
    // 大小已完成检查，不会超过上面预留的容量。
    bytes.resize(wanted, 0);
    file.read_exact(&mut bytes)
        .map_err(|error| failure(StorageStage::Read, error))?;
    Ok(bytes)
}

fn failure(stage: StorageStage, source: io::Error) -> StorageError {
    StorageError::Io {
        stage,
        source,
        rolled_back: false,
    }
}

fn worker_lost(error: tokio::task::JoinError) -> StorageError {
    StorageError::UnknownState {
        stage: StorageStage::Write,
        source: Box::new(error),
        recovery: None,
    }
}
