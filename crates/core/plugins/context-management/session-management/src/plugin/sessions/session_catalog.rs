use context_management_contracts::{
    SessionCatalogEntry, SessionCatalogError, SessionCatalogReader,
};

use context_management_contracts::services::SessionCatalogService;

use cordis_plugin_sdk::{
    GenerationCancellation, InjectSpec, Plugin, PluginRunContext, ResourceError, Service,
};

use std::{convert::Infallible, sync::Arc};

struct ManagedSessionCatalog {
    backend: Arc<dyn SessionCatalogReader>,
    cancellation: GenerationCancellation,
}

impl SessionCatalogReader for ManagedSessionCatalog {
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

pub struct SessionCatalogPlugin;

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
        context: PluginRunContext,
        backend: &Self::Input,
    ) -> Result<(), Self::ApplyError> {
        context.provide(Arc::new(SessionCatalogService::new(Arc::new(
            ManagedSessionCatalog {
                backend: backend.clone(),
                cancellation: context.cancellation(),
            },
        ))))?;
        Ok(())
    }
}
