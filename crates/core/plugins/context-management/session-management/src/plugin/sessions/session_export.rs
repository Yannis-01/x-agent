use session_management_contracts::{
    SessionExportAudit, SessionExportError, SessionExportQuery, SessionExportReceipt,
    SessionExportSnapshot, SessionExportStore,
};

use session_management_contracts::services::SessionExportService;

use cordis_plugin_sdk::{
    GenerationCancellation, InjectSpec, Plugin, PluginRunContext, ResourceError, Service,
};

use std::{convert::Infallible, sync::Arc};

struct ManagedSessionExport {
    store: Arc<dyn SessionExportStore>,
    cancellation: GenerationCancellation,
}

impl ManagedSessionExport {
    fn active_store(&self) -> Result<&dyn SessionExportStore, SessionExportError> {
        if self.cancellation.is_cancelled() {
            return Err(SessionExportError::Unavailable);
        }
        Ok(self.store.as_ref())
    }
}

impl SessionExportStore for ManagedSessionExport {
    fn begin_export(
        &self,
        query: SessionExportQuery<'_>,
        key_digest: &str,
    ) -> Result<[u8; 32], SessionExportError> {
        self.active_store()?.begin_export(query, key_digest)
    }

    fn read_export(
        &self,
        query: SessionExportQuery<'_>,
    ) -> Result<SessionExportSnapshot, SessionExportError> {
        self.active_store()?.read_export(query)
    }

    fn commit_export(
        &self,
        audit: SessionExportAudit<'_>,
    ) -> Result<SessionExportReceipt, SessionExportError> {
        self.active_store()?.commit_export(audit)
    }

    fn authorize_export(&self, session: &str, owner: &str) -> Result<(), SessionExportError> {
        self.active_store()?.authorize_export(session, owner)
    }
}

pub struct SessionExportPlugin;

impl Plugin for SessionExportPlugin {
    type Config = Arc<dyn SessionExportStore>;
    type Input = Self::Config;
    type PrepareError = Infallible;
    type ApplyError = ResourceError;

    fn name(&self) -> &str {
        SessionExportService::NAME
    }

    fn prepare(&self, store: Self::Config) -> Result<Self::Input, Self::PrepareError> {
        Ok(store)
    }

    fn inject(&self, _: &Self::Input) -> InjectSpec {
        InjectSpec::none()
    }

    async fn apply(
        &self,
        context: PluginRunContext,
        store: &Self::Input,
    ) -> Result<(), Self::ApplyError> {
        context.provide(Arc::new(SessionExportService::new(Arc::new(
            ManagedSessionExport {
                store: store.clone(),
                cancellation: context.cancellation(),
            },
        ))))?;
        Ok(())
    }
}
