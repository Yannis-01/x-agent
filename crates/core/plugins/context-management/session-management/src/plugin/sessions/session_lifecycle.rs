use core_contracts::{
    SessionCommand, SessionLifecycleError, SessionLifecycleStore, SessionTransition,
};

use session_management_contracts::services::SessionLifecycleService;

use cordis_plugin_sdk::{
    GenerationCancellation, InjectSpec, Plugin, PluginRunContext, ResourceError, Service,
};

use std::{convert::Infallible, sync::Arc};

struct ManagedSessionLifecycle {
    writer: Arc<dyn SessionLifecycleStore>,
    cancellation: GenerationCancellation,
}

impl SessionLifecycleStore for ManagedSessionLifecycle {
    fn change(
        &self,
        command: SessionCommand<'_>,
    ) -> Result<SessionTransition, SessionLifecycleError> {
        if self.cancellation.is_cancelled() {
            return Err(SessionLifecycleError::Unavailable);
        }
        // 已接纳的同步事务自行提交或回滚，代次退役后拒绝新命令。
        self.writer.change(command)
    }
}

pub struct SessionLifecyclePlugin;

impl Plugin for SessionLifecyclePlugin {
    type Config = Arc<dyn SessionLifecycleStore>;
    type Input = Self::Config;
    type PrepareError = Infallible;
    type ApplyError = ResourceError;

    fn name(&self) -> &str {
        SessionLifecycleService::NAME
    }

    fn prepare(&self, writer: Self::Config) -> Result<Self::Input, Infallible> {
        Ok(writer)
    }

    fn inject(&self, _: &Self::Input) -> InjectSpec {
        InjectSpec::none()
    }

    async fn apply(
        &self,
        ctx: PluginRunContext,
        writer: &Self::Input,
    ) -> Result<(), ResourceError> {
        ctx.provide(Arc::new(SessionLifecycleService::new(Arc::new(
            ManagedSessionLifecycle {
                writer: writer.clone(),
                cancellation: ctx.cancellation(),
            },
        ))))?;
        Ok(())
    }
}
