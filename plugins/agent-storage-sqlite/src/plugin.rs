//! 将应用已验证的 SQLite 连接发布为持久化 Service，保持恢复和连接配置。

use crate::SqliteStore;
use cordis_kernel::{ApplyContext, InjectSpec, Plugin, ResourceError, Service};
use std::{convert::Infallible, sync::Arc};

impl Service for SqliteStore {
    const NAME: &'static str = "codeagent.persistence.sqlite";
}

/// 将应用已验证的 SQLite 连接发布为持久化 Service，保持恢复和连接配置。
pub struct SqliteStoragePlugin;

impl Plugin for SqliteStoragePlugin {
    type Config = SqliteStore;
    type Input = Arc<SqliteStore>;
    type PrepareError = Infallible;
    type ApplyError = ResourceError;

    fn name(&self) -> &str {
        SqliteStore::NAME
    }

    fn prepare(&self, config: Self::Config) -> Result<Self::Input, Self::PrepareError> {
        // 启动编排已校验并选择主库或只读副本。发布复用该连接及它的健康状态。
        Ok(Arc::new(config))
    }

    fn inject(&self, _input: &Self::Input) -> InjectSpec {
        InjectSpec::none()
    }

    async fn apply(
        &self,
        context: ApplyContext,
        service: &Self::Input,
    ) -> Result<(), ResourceError> {
        context.provide(service.clone())?;
        Ok(())
    }
}
