//! 发布经过启动装配选择的可信事件读取器。

use agent_contracts::{VerifiedEventPage, VerifiedEventReadError, VerifiedEventReader};
use cordis_kernel::{
    ApplyContext, GenerationCancellation, InjectSpec, Plugin, ResourceError, Service,
};
use std::{convert::Infallible, sync::Arc};

pub(crate) struct EventReadService {
    backend: Arc<dyn VerifiedEventReader>,
    cancellation: GenerationCancellation,
}

impl Service for EventReadService {
    const NAME: &'static str = "codeagent.events.verified-reader";
}

impl EventReadService {
    fn backend(&self) -> Result<&dyn VerifiedEventReader, VerifiedEventReadError> {
        if self.cancellation.is_cancelled() {
            return Err(VerifiedEventReadError::Unavailable);
        }
        Ok(self.backend.as_ref())
    }
}

impl VerifiedEventReader for EventReadService {
    fn event_head(&self, session: &str) -> Result<Option<i64>, VerifiedEventReadError> {
        self.backend()?.event_head(session)
    }

    fn event_position_exists(
        &self,
        session: &str,
        sequence: i64,
    ) -> Result<bool, VerifiedEventReadError> {
        self.backend()?.event_position_exists(session, sequence)
    }

    fn read_verified_events(
        &self,
        session: &str,
        after_sequence: i64,
        limit: usize,
    ) -> Result<VerifiedEventPage, VerifiedEventReadError> {
        self.backend()?
            .read_verified_events(session, after_sequence, limit)
    }
}

pub(crate) struct EventReadPlugin;

impl Plugin for EventReadPlugin {
    type Config = Arc<dyn VerifiedEventReader>;
    type Input = Self::Config;
    type PrepareError = Infallible;
    type ApplyError = ResourceError;

    fn name(&self) -> &str {
        EventReadService::NAME
    }

    fn prepare(&self, backend: Self::Config) -> Result<Self::Input, Self::PrepareError> {
        Ok(backend)
    }

    fn inject(&self, _: &Self::Input) -> InjectSpec {
        InjectSpec::none()
    }

    async fn apply(
        &self,
        ctx: ApplyContext,
        backend: &Self::Input,
    ) -> Result<(), Self::ApplyError> {
        ctx.provide(Arc::new(EventReadService {
            backend: backend.clone(),
            cancellation: ctx.cancellation(),
        }))?;
        Ok(())
    }
}
