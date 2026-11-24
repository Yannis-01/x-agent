//! 本机 Session 创建命令的可信 Cordis 服务。

use agent_contracts::{SessionCreateCommand, SessionCreateError, SessionCreator};
use cordis_kernel::{
    ApplyContext, GenerationCancellation, InjectSpec, Plugin, ResourceError, Service,
};
use std::{convert::Infallible, sync::Arc};

pub(crate) struct SessionCreateService {
    creator: Arc<dyn SessionCreator>,
    cancellation: GenerationCancellation,
}

impl Service for SessionCreateService {
    const NAME: &'static str = "codeagent.sessions.create";
}

impl SessionCreator for SessionCreateService {
    fn create_session(&self, command: SessionCreateCommand<'_>) -> Result<(), SessionCreateError> {
        if self.cancellation.is_cancelled() {
            return Err(SessionCreateError::Unavailable);
        }
        // 已接纳的事务继续返回实际结果，避免在提交后误报失败。
        self.creator.create_session(command)
    }
}

pub(crate) struct SessionCreatePlugin;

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
        ctx: ApplyContext,
        creator: &Self::Input,
    ) -> Result<(), Self::ApplyError> {
        ctx.provide(Arc::new(SessionCreateService {
            creator: creator.clone(),
            cancellation: ctx.cancellation(),
        }))?;
        Ok(())
    }
}
