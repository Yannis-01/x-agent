//! 将恢复协调器绑定到已发布的应用状态与 SQLite 存储代次。

use crate::{RecoveryCoordinator, RecoveryError, RecoveryPlan};
use agent_app::AppService;
use agent_storage_sqlite::{RecoveryReport, SqliteStore};
use cordis_kernel::{
    ApplyContext, GenerationCancellation, InjectSpec, Plugin, ResourceError, Service,
    ServiceLookupError,
};
use std::{
    convert::Infallible,
    sync::{Arc, Mutex, MutexGuard, Weak},
};
use thiserror::Error;

#[derive(Debug, Error)]
pub enum RecoveryServiceError {
    #[error("恢复服务或其依赖已停用")]
    Unavailable,
    #[error("恢复协调器状态已损坏")]
    CoordinatorPoisoned,
    #[error(transparent)]
    Recovery(#[from] RecoveryError),
}

pub struct RecoveryService {
    coordinator: Mutex<RecoveryCoordinator>,
    app: Weak<AppService>,
    storage: Weak<SqliteStore>,
    cancellation: GenerationCancellation,
}

impl Service for RecoveryService {
    const NAME: &'static str = "codeagent.recovery";
}

impl RecoveryService {
    fn dependencies(&self) -> Result<(Arc<AppService>, Arc<SqliteStore>), RecoveryServiceError> {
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

    pub fn scan(&self) -> Result<RecoveryPlan, RecoveryServiceError> {
        let mut coordinator = self.lock()?;
        let (_, storage) = self.dependencies()?;
        Ok(coordinator.scan(&storage)?)
    }

    /// 保持启动恢复顺序，先验证全局队列，再提交各 Session 的恢复标记。
    pub fn synchronize_startup(&self) -> Result<RecoveryReport, RecoveryServiceError> {
        let coordinator = self.lock()?;
        let (_, storage) = self.dependencies()?;
        Ok(coordinator
            .synchronize_startup(&storage)
            .map_err(RecoveryError::from)?)
    }

    pub fn last_plan(&self) -> Result<Option<RecoveryPlan>, RecoveryServiceError> {
        let coordinator = self.lock()?;
        self.dependencies()?;
        Ok(coordinator.last_plan().cloned())
    }

    /// 使用既有恢复算法复核计划，在发布的 AppState 上提交恢复动作。
    pub fn apply_plan(&self, plan: &RecoveryPlan) -> Result<usize, RecoveryServiceError> {
        let (app, storage) = self.dependencies()?;
        let mut app = app.lock().map_err(|_| RecoveryServiceError::Unavailable)?;
        let coordinator = self.lock()?;
        Ok(coordinator.apply_plan(&storage, plan, &mut app)?)
    }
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
            .require::<SqliteStore>()
    }

    async fn apply(&self, ctx: ApplyContext, schema: &Self::Input) -> Result<(), Self::ApplyError> {
        let app = ctx.try_service::<AppService>()?;
        let storage = ctx.try_service::<SqliteStore>()?;
        ctx.provide(Arc::new(RecoveryService {
            coordinator: Mutex::new(RecoveryCoordinator::new(schema.clone())),
            app: Arc::downgrade(&app),
            storage: Arc::downgrade(&storage),
            cancellation: ctx.cancellation(),
        }))?;
        Ok(())
    }
}
