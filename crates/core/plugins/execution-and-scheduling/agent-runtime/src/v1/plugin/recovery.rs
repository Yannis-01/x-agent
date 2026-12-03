use agent_runtime_contracts::services::RecoveryServiceBackend;
pub use agent_runtime_contracts::services::{RecoveryService, RecoveryServiceError};
// 将恢复协调器绑定到已发布的应用状态与 SQLite 存储代次。

mod evidence;
pub use evidence::{RecoveryEvidencePlugin, RecoveryEvidenceService};

use crate::v1::recovery::{RecoveryCoordinator, RecoveryError, RecoveryPlan};
use agent_runtime_contracts::recovery::RecoveryReport;
use agent_runtime_contracts::services::{
    AppRecoveryService as AppService, RecoveryStoreService as StoreService,
};
use cordis_plugin_sdk::{
    GenerationCancellation, InjectSpec, Plugin, PluginRunContext, ResourceError, Service,
    ServiceLookupError,
};
use std::{
    convert::Infallible,
    sync::{Arc, Mutex, MutexGuard, Weak},
};
use thiserror::Error;

struct ManagedRecoveryService {
    coordinator: Mutex<RecoveryCoordinator>,
    app: Weak<AppService>,
    storage: Weak<StoreService>,
    cancellation: GenerationCancellation,
}

impl ManagedRecoveryService {
    fn dependencies(&self) -> Result<(Arc<AppService>, Arc<StoreService>), RecoveryServiceError> {
        let app = self.app.upgrade().filter(|app| app.is_active());
        match (app, self.storage.upgrade()) {
            (Some(app), Some(storage)) if !self.cancellation.is_cancelled() => Ok((app, storage)),
            _ => Err(RecoveryServiceError::Unavailable),
        }
    }

    fn lock(&self) -> Result<MutexGuard<'_, RecoveryCoordinator>, RecoveryServiceError> {
        if self.cancellation.is_cancelled() {
            return Err(RecoveryServiceError::Unavailable);
        }
        let coordinator = self
            .coordinator
            .lock()
            .map_err(|_| RecoveryServiceError::CoordinatorPoisoned)?;
        if self.cancellation.is_cancelled() {
            return Err(RecoveryServiceError::Unavailable);
        }
        Ok(coordinator)
    }

    // 保持启动恢复顺序，先验证全局队列，再提交各 Session 的恢复标记。

    // 使用既有恢复算法复核计划，在发布的 AppState 上提交恢复动作。
}

#[derive(Debug, Error)]
pub enum RecoveryPluginError {
    #[error(transparent)]
    Lookup(#[from] ServiceLookupError),
    #[error(transparent)]
    Publish(#[from] ResourceError),
}

#[derive(Default)]
pub struct RecoveryPlugin;

impl RecoveryPlugin {
    pub const fn new() -> Self {
        Self
    }
}

impl Plugin for RecoveryPlugin {
    type Config = String;
    type Input = Self::Config;
    type PrepareError = Infallible;
    type ApplyError = RecoveryPluginError;

    fn name(&self) -> &str {
        RecoveryService::NAME
    }

    fn prepare(&self, schema: Self::Config) -> Result<Self::Input, Self::PrepareError> {
        Ok(schema)
    }

    fn inject(&self, _: &Self::Input) -> InjectSpec {
        InjectSpec::none()
            .require::<AppService>()
            .require::<StoreService>()
    }

    async fn apply(
        &self,
        ctx: PluginRunContext,
        schema: &Self::Input,
    ) -> Result<(), Self::ApplyError> {
        let app = ctx.service_snapshot::<AppService>()?;
        let storage = ctx.service_snapshot::<StoreService>()?;
        ctx.provide(Arc::new(RecoveryService::new(ManagedRecoveryService {
            coordinator: Mutex::new(RecoveryCoordinator::new(schema.clone())),
            app: Arc::downgrade(&app),
            storage: Arc::downgrade(&storage),
            cancellation: ctx.cancellation(),
        })))?;
        Ok(())
    }
}

impl RecoveryServiceBackend for ManagedRecoveryService {
    fn scan(&self) -> Result<RecoveryPlan, RecoveryServiceError> {
        let mut coordinator = self.lock()?;
        let (_, storage) = self.dependencies()?;
        Ok(coordinator.scan(storage.as_ref())?)
    }
    fn synchronize_startup(&self) -> Result<RecoveryReport, RecoveryServiceError> {
        let coordinator = self.lock()?;
        let (_, storage) = self.dependencies()?;
        Ok(coordinator
            .synchronize_startup(storage.as_ref())
            .map_err(RecoveryError::from)?)
    }
    fn last_plan(&self) -> Result<Option<RecoveryPlan>, RecoveryServiceError> {
        let coordinator = self.lock()?;
        self.dependencies()?;
        Ok(coordinator.last_plan().cloned())
    }
    fn apply_plan(&self, plan: &RecoveryPlan) -> Result<usize, RecoveryServiceError> {
        let (app, storage) = self.dependencies()?;
        let mut app = app.as_ref().clone();
        let coordinator = self.lock()?;
        Ok(coordinator.apply_plan(storage.as_ref(), plan, &mut app)?)
    }
}
