//! 将可检索记忆显式绑定到当前 SQLite Service。

mod retrieval_service;
pub use retrieval_service::{MemoryService, publish_memory};

use crate::SqliteMemory;
use cordis_plugin_sdk::{InjectSpec, Plugin, PluginRunContext, ResourceError, ServiceLookupError};
use session_management_contracts::services::MemoryStoreService;
use std::convert::Infallible;
use thiserror::Error;

#[derive(Debug, Error)]
pub enum MemoryPluginError {
    #[error("SQLite memory storage service unavailable")]
    Storage(#[from] ServiceLookupError),
    #[error("cannot register SQLite memory service")]
    Registration(#[from] ResourceError),
}

/// SQLite 服务发布后，使用当前代次的存储实例挂载 FTS5 记忆。
pub struct SqliteMemoryPlugin;

impl Plugin for SqliteMemoryPlugin {
    type Config = ();
    type Input = ();
    type PrepareError = Infallible;
    type ApplyError = MemoryPluginError;

    fn name(&self) -> &str {
        "codeagent.memory.sqlite"
    }

    fn prepare(&self, (): ()) -> Result<(), Self::PrepareError> {
        Ok(())
    }

    fn inject(&self, (): &()) -> InjectSpec {
        InjectSpec::none().require::<MemoryStoreService>()
    }

    async fn apply(&self, context: PluginRunContext, (): &()) -> Result<(), Self::ApplyError> {
        let store = context.service_snapshot::<MemoryStoreService>()?;
        publish_memory(&context, SqliteMemory::new(store.as_ref().clone()))?;
        Ok(())
    }
}

mod factory;
pub use factory::{Activation, Factory};
