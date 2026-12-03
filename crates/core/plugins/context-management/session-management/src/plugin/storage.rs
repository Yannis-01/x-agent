//! 将应用已验证的 SQLite 连接发布为持久化 Service，保持恢复和连接配置。

mod credentials;
mod maintenance;
mod memory;
mod recovery;
use crate::storage::SqliteStore;
use context_management_contracts::services::MemoryStoreService;
use cordis_plugin_sdk::{InjectSpec, Plugin, PluginRunContext, ResourceError, Service};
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
        context: PluginRunContext,
        service: &Self::Input,
    ) -> Result<(), ResourceError> {
        let gate = Arc::new(StoreGeneration {
            generation: context.cancellation(),
            activity: agent_runtime_activity::DetachedWrites::default(),
        });
        let retiring = gate.clone();
        context.defer("effect", move || async move {
            retiring.activity.close_and_drain().await;
            Ok::<_, Infallible>(())
        })?;
        context.provide(service.clone())?;
        context.provide(Arc::new(
            core_runtime_services::maintenance::MaintenanceStoreService(Arc::new(
                maintenance::ManagedMaintenanceStore {
                    store: service.as_ref().clone(),
                    gate: gate.clone(),
                },
            )),
        ))?;
        context.provide(Arc::new(
            agent_runtime_contracts::services::PrimaryStorageService(service.clone()),
        ))?;
        context.provide(Arc::new(
            identity_and_credentials_contracts::services::DeviceCredentialStoreService(Arc::new(
                credentials::ManagedCredentialStore {
                    store: service.as_ref().clone(),
                    gate: gate.clone(),
                },
            )),
        ))?;
        context.provide(Arc::new(
            agent_runtime_contracts::services::RecoveryStoreService::new(
                recovery::ManagedRecoveryStore {
                    store: service.as_ref().clone(),
                    gate: gate.clone(),
                },
            ),
        ))?;
        context.provide(Arc::new(MemoryStoreService::new(
            memory::ManagedMemoryStore {
                store: service.as_ref().clone(),
                gate: gate.clone(),
            },
        )))?;
        Ok(())
    }
}

impl agent_runtime_contracts::services::PrimaryStorageHealth for SqliteStore {
    fn runtime_fault(&self) -> Option<agent_runtime_contracts::recovery::RuntimeStorageFault> {
        self.runtime_fault()
    }
    fn probe_runtime_schema(&self) {
        let _ = self.check_runtime_schema();
    }
}

struct StoreGeneration {
    generation: cordis_plugin_sdk::GenerationCancellation,
    activity: agent_runtime_activity::DetachedWrites,
}
impl StoreGeneration {
    fn enter(&self) -> Option<agent_runtime_activity::DetachedWritePermit> {
        if self.generation.is_cancelled() {
            return None;
        }
        let permit = self.activity.admit()?;
        (!self.generation.is_cancelled()).then_some(permit)
    }
}
