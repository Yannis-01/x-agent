//! 已发布正文的 Cordis 读端口，退役时停止返回内容。

use agent_contracts::{CompletedSessionMessage, SessionMessageQuery, SessionMessageReader};
use cordis_kernel::{
    ApplyContext, GenerationCancellation, InjectSpec, Plugin, ResourceError, Service,
};
use std::{convert::Infallible, io, sync::Arc};

pub(crate) struct SessionMessageService {
    reader: Arc<dyn SessionMessageReader>,
    generation: GenerationCancellation,
}

impl Service for SessionMessageService {
    const NAME: &'static str = "codeagent.sessions.messages";
}

impl SessionMessageReader for SessionMessageService {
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

impl SessionMessageService {
    fn require_active(&self) -> io::Result<()> {
        if self.generation.is_cancelled() {
            Err(io::Error::other("message read service is unavailable"))
        } else {
            Ok(())
        }
    }
}

pub(crate) struct SessionMessagePlugin;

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

    async fn apply(&self, ctx: ApplyContext, reader: &Self::Input) -> Result<(), Self::ApplyError> {
        ctx.provide(Arc::new(SessionMessageService {
            reader: reader.clone(),
            generation: ctx.cancellation(),
        }))?;
        Ok(())
    }
}
