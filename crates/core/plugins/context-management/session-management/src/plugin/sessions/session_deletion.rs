use context_management_contracts::{
    SessionDeletion, SessionDeletionCommit, SessionDeletionError, SessionDeletionPreview,
    SessionDeletionStore,
};

use context_management_contracts::services::SessionDeletionService;

use cordis_plugin_sdk::{
    GenerationCancellation, InjectSpec, Plugin, PluginRunContext, ResourceError, Service,
};

use std::{convert::Infallible, sync::Arc};

struct ManagedSessionDeletion {
    store: Arc<dyn SessionDeletionStore>,
    generation: GenerationCancellation,
}

impl ManagedSessionDeletion {
    fn require_active(&self) -> Result<(), SessionDeletionError> {
        if self.generation.is_cancelled() {
            Err(SessionDeletionError::Unavailable)
        } else {
            Ok(())
        }
    }
}

impl SessionDeletionStore for ManagedSessionDeletion {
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

pub struct SessionDeletionPlugin;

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

    async fn apply(
        &self,
        ctx: PluginRunContext,
        store: &Self::Input,
    ) -> Result<(), Self::ApplyError> {
        ctx.provide(Arc::new(SessionDeletionService::new(Arc::new(
            ManagedSessionDeletion {
                store: store.clone(),
                generation: ctx.cancellation(),
            },
        ))))?;
        Ok(())
    }
}
