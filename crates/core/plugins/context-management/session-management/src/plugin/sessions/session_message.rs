use session_management_contracts::{
    CompletedSessionMessage, SessionMessageQuery, SessionMessageReader,
};

use session_management_contracts::services::SessionMessageService;

use cordis_plugin_sdk::{
    GenerationCancellation, InjectSpec, Plugin, PluginRunContext, ResourceError, Service,
};

use std::{convert::Infallible, io, sync::Arc};

struct ManagedSessionMessage {
    reader: Arc<dyn SessionMessageReader>,
    generation: GenerationCancellation,
}

impl ManagedSessionMessage {
    fn require_active(&self) -> io::Result<()> {
        if self.generation.is_cancelled() {
            Err(io::Error::other("message read service is unavailable"))
        } else {
            Ok(())
        }
    }
}

impl SessionMessageReader for ManagedSessionMessage {
    fn completed_message(
        &self,
        query: SessionMessageQuery<'_>,
    ) -> io::Result<Option<CompletedSessionMessage>> {
        self.require_active()?;
        let result = self.reader.completed_message(query);
        self.require_active()?;
        result
    }
}

pub struct SessionMessagePlugin;

impl Plugin for SessionMessagePlugin {
    type Config = Arc<dyn SessionMessageReader>;
    type Input = Self::Config;
    type PrepareError = Infallible;
    type ApplyError = ResourceError;

    fn name(&self) -> &str {
        SessionMessageService::NAME
    }

    fn prepare(&self, reader: Self::Config) -> Result<Self::Input, Self::PrepareError> {
        Ok(reader)
    }

    fn inject(&self, _: &Self::Input) -> InjectSpec {
        InjectSpec::none()
    }

    async fn apply(
        &self,
        ctx: PluginRunContext,
        reader: &Self::Input,
    ) -> Result<(), Self::ApplyError> {
        ctx.provide(Arc::new(SessionMessageService::new(Arc::new(
            ManagedSessionMessage {
                reader: reader.clone(),
                generation: ctx.cancellation(),
            },
        ))))?;
        Ok(())
    }
}
