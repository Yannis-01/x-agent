use context_management_contracts::{SessionCreateCommand, SessionCreateError, SessionCreator};

use context_management_contracts::services::SessionCreateService;

use cordis_plugin_sdk::{
    GenerationCancellation, InjectSpec, Plugin, PluginRunContext, ResourceError, Service,
};

use std::{convert::Infallible, sync::Arc};

struct ManagedSessionCreate {
    creator: Arc<dyn SessionCreator>,
    cancellation: GenerationCancellation,
}

impl SessionCreator for ManagedSessionCreate {
    fn create_session(&self, command: SessionCreateCommand<'_>) -> Result<(), SessionCreateError> {
        if self.cancellation.is_cancelled() {
            return Err(SessionCreateError::Unavailable);
        }
        // 已接纳的事务继续返回实际结果，避免在提交后误报失败。
        self.creator.create_session(command)
    }
}

pub struct SessionCreatePlugin;

impl Plugin for SessionCreatePlugin {
    type Config = Arc<dyn SessionCreator>;
    type Input = Self::Config;
    type PrepareError = Infallible;
    type ApplyError = ResourceError;

    fn name(&self) -> &str {
        SessionCreateService::NAME
    }

    fn prepare(&self, creator: Self::Config) -> Result<Self::Input, Self::PrepareError> {
        Ok(creator)
    }

    fn inject(&self, _: &Self::Input) -> InjectSpec {
        InjectSpec::none()
    }

    async fn apply(
        &self,
        ctx: PluginRunContext,
        creator: &Self::Input,
    ) -> Result<(), Self::ApplyError> {
        ctx.provide(Arc::new(SessionCreateService::new(Arc::new(
            ManagedSessionCreate {
                creator: creator.clone(),
                cancellation: ctx.cancellation(),
            },
        ))))?;
        Ok(())
    }
}
