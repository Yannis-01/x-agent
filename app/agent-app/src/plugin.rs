//! 会话与 Turn 协调器的 Cordis 服务入口。

use crate::AppState;
use cordis_kernel::{
    ApplyContext, GenerationCancellation, InjectSpec, Plugin, ResourceError, Service,
};
use std::{
    convert::Infallible,
    sync::{Arc, Mutex, MutexGuard, TryLockError},
};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum AppAccessError {
    Unavailable,
    Busy,
    Poisoned,
}

pub struct AppService {
    state: Arc<Mutex<AppState>>,
    cancellation: GenerationCancellation,
}

impl Service for AppService {
    const NAME: &'static str = "codeagent.application";
}

impl AppService {
    pub fn is_active(&self) -> bool {
        !self.cancellation.is_cancelled()
    }

    /// 装配阶段核对业务状态容器的身份，业务操作通过 `lock` 复核代次。
    pub fn owns_state(&self, state: &Arc<Mutex<AppState>>) -> bool {
        Arc::ptr_eq(&self.state, state)
    }

    pub fn lock(&self) -> Result<MutexGuard<'_, AppState>, AppAccessError> {
        self.check_active()?;
        let guard = self.state.lock().map_err(|_| AppAccessError::Poisoned)?;
        // 锁等候期间插件可能已进入排空。仅接纳仍有效的业务操作。
        self.check_active()?;
        Ok(guard)
    }

    pub fn try_lock(&self) -> Result<MutexGuard<'_, AppState>, AppAccessError> {
        self.check_active()?;
        let guard = self.state.try_lock().map_err(|error| match error {
            TryLockError::WouldBlock => AppAccessError::Busy,
            TryLockError::Poisoned(_) => AppAccessError::Poisoned,
        })?;
        self.check_active()?;
        Ok(guard)
    }

    fn check_active(&self) -> Result<(), AppAccessError> {
        self.is_active()
            .then_some(())
            .ok_or(AppAccessError::Unavailable)
    }
}

#[derive(Default)]
pub struct AppPlugin;

impl AppPlugin {
    pub const fn new() -> Self {
        Self
    }
}

impl Plugin for AppPlugin {
    type Config = Arc<Mutex<AppState>>;
    type Input = Self::Config;
    type PrepareError = Infallible;
    type ApplyError = ResourceError;

    fn name(&self) -> &str {
        AppService::NAME
    }

    fn prepare(&self, state: Self::Config) -> Result<Self::Input, Self::PrepareError> {
        Ok(state)
    }

    fn inject(&self, _: &Self::Input) -> InjectSpec {
        InjectSpec::none()
    }

    async fn apply(&self, ctx: ApplyContext, state: &Self::Input) -> Result<(), Self::ApplyError> {
        ctx.provide(Arc::new(AppService {
            state: Arc::clone(state),
            cancellation: ctx.cancellation(),
        }))?;
        Ok(())
    }
}
