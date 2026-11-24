//! 应用选择的可信会话目录及其运行代次边界。

use agent_contracts::{SessionCatalogEntry, SessionCatalogError, SessionCatalogReader};
use cordis_kernel::{
    ApplyContext, GenerationCancellation, InjectSpec, Plugin, ResourceError, Service,
};
use std::{convert::Infallible, sync::Arc};

pub(crate) struct SessionCatalogService {
    backend: Arc<dyn SessionCatalogReader>,
    cancellation: GenerationCancellation,
}

impl Service for SessionCatalogService {
    const NAME: &'static str = "codeagent.sessions.catalog";
}

impl SessionCatalogReader for SessionCatalogService {
    fn read_session_catalog(
        &self,
        owner: &str,
        after: Option<&str>,
        limit: u32,
    ) -> Result<Vec<SessionCatalogEntry>, SessionCatalogError> {
        if self.cancellation.is_cancelled() {
            return Err(SessionCatalogError);
        }
        self.backend.read_session_catalog(owner, after, limit)
    }
}

pub(crate) struct SessionCatalogPlugin;

impl Plugin for SessionCatalogPlugin {
    type Config = Arc<dyn SessionCatalogReader>;
    type Input = Self::Config;
    type PrepareError = Infallible;
    type ApplyError = ResourceError;

    fn name(&self) -> &str {
        SessionCatalogService::NAME
    }

    fn prepare(&self, backend: Self::Config) -> Result<Self::Input, Self::PrepareError> {
        Ok(backend)
    }

    fn inject(&self, _: &Self::Input) -> InjectSpec {
        InjectSpec::none()
    }

    async fn apply(
        &self,
        context: ApplyContext,
        backend: &Self::Input,
    ) -> Result<(), Self::ApplyError> {
        context.provide(Arc::new(SessionCatalogService {
            backend: backend.clone(),
            cancellation: context.cancellation(),
        }))?;
        Ok(())
    }
}
