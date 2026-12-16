//! 发布 `agent_kernel.run_store.v1`：耐久 SQLite RunStore 的 Cordis 提供方。
//!
//! 装配方持有具体 `Arc<SqliteRunStore>` 句柄（用于恢复协调与受限授权镜像），
//! 本插件只把同一实例以 `SharedSqliteRunStore` 包装发布为 RunStore 服务槽。
//! ExecutionGrantMirrorWriter 不在此发布为通用服务：由装配方在装配期把同一
//! 具体句柄有限授予 PolicyService 提供方（adapters_and_migration.md 4.1）。

use std::sync::Arc;

use agent_runtime_contracts::agent_kernel::AgentKernelRunStoreService;
use cordis_plugin_sdk::{InjectSpec, Plugin, PluginRunContext, Service};

use crate::{SharedSqliteRunStore, SqliteRunStore};

/// 把调用方打开的耐久 RunStore 发布为 `agent_kernel.run_store.v1`。
pub struct SqliteRunStorePlugin;

impl Plugin for SqliteRunStorePlugin {
    type Config = Arc<SqliteRunStore>;
    type Input = Arc<SqliteRunStore>;
    type PrepareError = std::convert::Infallible;
    type ApplyError = std::io::Error;

    fn name(&self) -> &str {
        AgentKernelRunStoreService::NAME
    }

    fn prepare(&self, config: Self::Config) -> Result<Self::Input, Self::PrepareError> {
        Ok(config)
    }

    fn inject(&self, _input: &Self::Input) -> InjectSpec {
        InjectSpec::none()
    }

    async fn apply(
        &self,
        context: PluginRunContext,
        input: &Self::Input,
    ) -> Result<(), Self::ApplyError> {
        context
            .provide(Arc::new(AgentKernelRunStoreService {
                api: Box::new(SharedSqliteRunStore(Arc::clone(input))),
            }))
            .map_err(std::io::Error::other)?;
        Ok(())
    }
}
