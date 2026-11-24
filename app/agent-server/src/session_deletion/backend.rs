//! Session 删除的可信服务，管理预览与确认入口的运行代次。

use agent_contracts::{
    SessionDeletion, SessionDeletionCommit, SessionDeletionError, SessionDeletionPreview,
    SessionDeletionStore,
};
use cordis_kernel::{
    ApplyContext, GenerationCancellation, InjectSpec, Plugin, ResourceError, Service,
};
use std::{convert::Infallible, sync::Arc};

pub(crate) struct SessionDeletionService {
    store: Arc<dyn SessionDeletionStore>,
    generation: GenerationCancellation,
}

impl Service for SessionDeletionService {
    const NAME: &'static str = "codeagent.sessions.deletion";
}

impl SessionDeletionService {
    fn require_active(&self) -> Result<(), SessionDeletionError> {
        if self.generation.is_cancelled() {
            Err(SessionDeletionError::Unavailable)
        } else {
            Ok(())
        }
    }
}

impl SessionDeletionStore for SessionDeletionService {
    fn preview(
        &self,
        command: SessionDeletion<'_>,
        token_digest: [u8; 32],
    ) -> Result<SessionDeletionPreview, SessionDeletionError> {
        self.require_active()?;
        self.store.preview(command, token_digest)
    }

    fn stage_confirmation<'a>(
        &'a self,
        command: SessionDeletion<'a>,
        token_digest: [u8; 32],
    ) -> Result<SessionDeletionCommit<'a>, SessionDeletionError> {
        self.require_active()?;
        let prepared = self.store.stage_confirmation(command, token_digest);
        self.require_active()?;
        let commit = prepared?;
        Ok(Box::new(move || {
            // 等待应用锁期间服务可能退役，提交之前须再次核对代次。
            self.require_active()?;
            commit()
        }))
    }
}

pub(crate) struct SessionDeletionPlugin;

impl Plugin for SessionDeletionPlugin {
    type Config = Arc<dyn SessionDeletionStore>;
    type Input = Self::Config;
    type PrepareError = Infallible;
    type ApplyError = ResourceError;

    fn name(&self) -> &str {
        SessionDeletionService::NAME
    }

    fn prepare(&self, store: Self::Config) -> Result<Self::Input, Self::PrepareError> {
        Ok(store)
    }

    fn inject(&self, _: &Self::Input) -> InjectSpec {
        InjectSpec::none()
    }

    async fn apply(&self, ctx: ApplyContext, store: &Self::Input) -> Result<(), Self::ApplyError> {
        ctx.provide(Arc::new(SessionDeletionService {
            store: store.clone(),
            generation: ctx.cancellation(),
        }))?;
        Ok(())
    }
}
