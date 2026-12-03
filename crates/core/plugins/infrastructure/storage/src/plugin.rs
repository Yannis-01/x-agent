//! 存储插件与 Cordis 的适配入口。

use std::{io, sync::Arc};

use cordis_plugin_sdk::{
    GenerationCancellation, InjectSpec, Plugin, PluginRunContext, ResourceError, Service,
};
use storage_contracts::services::StorageService;
use storage_contracts::storage::StorageError;

use crate::{
    LocalFileBackend, LocalJsonlBackend, LocalSqliteBackend, StorageConfig,
    resource::{OperationGate, ResourceRegistry},
};

mod factory;

pub use factory::{Activation, Factory};

/// 在一个 Cordis 插件代次中发布本地存储服务。
pub struct StoragePlugin;

impl Plugin for StoragePlugin {
    type Config = StorageConfig;
    type Input = StorageConfig;
    type PrepareError = StorageError;
    type ApplyError = ResourceError;

    fn name(&self) -> &str {
        StorageService::NAME
    }

    fn prepare(&self, config: StorageConfig) -> Result<StorageConfig, StorageError> {
        config.validate()?;
        Ok(config)
    }

    fn inject(&self, _: &StorageConfig) -> InjectSpec {
        InjectSpec::none()
    }

    async fn apply(
        &self,
        ctx: PluginRunContext,
        config: &StorageConfig,
    ) -> Result<(), ResourceError> {
        let runtime = StorageRuntime::new(config, ctx.cancellation());
        let service = runtime.service();
        ctx.defer("storage.close", move || async move {
            runtime.close_and_drain().await
        })?;
        ctx.provide(Arc::new(service))?;
        Ok(())
    }
}

struct StorageRuntime {
    file: Arc<LocalFileBackend>,
    jsonl: Arc<LocalJsonlBackend>,
    database: Arc<LocalSqliteBackend>,
}

impl StorageRuntime {
    fn new(config: &StorageConfig, generation: GenerationCancellation) -> Self {
        let gate = OperationGate::for_generation(config, generation);
        let registry = ResourceRegistry::new();
        let file = Arc::new(LocalFileBackend::with_scope(
            config.clone(),
            registry.clone(),
            gate.clone(),
        ));
        let jsonl = Arc::new(LocalJsonlBackend::with_scope(
            config.clone(),
            registry.clone(),
            gate.clone(),
        ));
        let database = Arc::new(LocalSqliteBackend::with_scope(
            config.clone(),
            registry,
            gate.clone(),
        ));
        Self {
            file,
            jsonl,
            database,
        }
    }

    fn service(&self) -> StorageService {
        StorageService::new(self.database.clone(), self.jsonl.clone(), self.file.clone())
    }

    async fn close_and_drain(self) -> io::Result<()> {
        // 先关闭 JSONL，确保退役时先推动当前批次落盘，
        // 然后再等待共享接纳门禁中的所有已接纳操作完成。
        let jsonl = self.jsonl.close_and_drain().await;
        let database = self.database.close_and_drain().await;
        match (jsonl, database) {
            (Ok(()), Ok(())) => Ok(()),
            (Err(error), Ok(())) | (Ok(()), Err(error)) => Err(io::Error::other(error)),
            (Err(jsonl), Err(database)) => Err(io::Error::other(format!(
                "JSONL cleanup failed: {jsonl}. SQLite cleanup failed: {database}"
            ))),
        }
    }
}
