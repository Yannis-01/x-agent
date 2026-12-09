//! Generation-scoped publication only; the explicit host owns local recording.
use crate::operations::{Core, OperationRecordsHost};
use cordis_plugin_sdk::{
    GenerationCancellation, InjectSpec, Plugin, PluginRunContext, ResourceError, Service,
};
use core_contracts::*;
use observability_service_contracts::OperationQueryService;
use observability_service_contracts::{
    ObservationError, OperationPage, OperationQuery, OperationRecordingHealth, OperationReference,
    OperationSnapshot,
};
use std::{convert::Infallible, num::NonZeroUsize, sync::Arc};

struct QueryView {
    core: Arc<Core>,
    generation: GenerationCancellation,
}
impl QueryView {
    fn open(&self) -> Result<(), ObservationError> {
        if self.generation.is_cancelled() {
            Err(ObservationError::Closed)
        } else {
            Ok(())
        }
    }
}
impl OperationQuery for QueryView {
    fn recent(&self, limit: NonZeroUsize) -> Result<OperationPage, ObservationError> {
        self.open()?;
        self.core.recent(limit)
    }
    fn lookup(
        &self,
        reference: &OperationReference,
    ) -> Result<Option<OperationSnapshot>, ObservationError> {
        self.open()?;
        self.core.lookup(reference)
    }
    fn health(&self) -> Result<OperationRecordingHealth, ObservationError> {
        self.open()?;
        self.core.health()
    }
}
/// Publishes actual read-only queries of an explicitly retained recording host.
/// No exporter or background worker is installed. Unloading closes this view,
/// not the assembler's local recorder; remounting cannot reset its active slots.
pub struct OperationRecordsPlugin;
impl Plugin for OperationRecordsPlugin {
    type Config = Arc<OperationRecordsHost>;
    type Input = Self::Config;
    type PrepareError = Infallible;
    type ApplyError = ResourceError;
    fn name(&self) -> &str {
        OperationQueryService::NAME
    }
    fn prepare(&self, config: Self::Config) -> Result<Self::Input, Self::PrepareError> {
        Ok(config)
    }
    fn inject(&self, _: &Self::Input) -> InjectSpec {
        InjectSpec::none()
    }
    async fn apply(
        &self,
        context: PluginRunContext,
        host: &Self::Input,
    ) -> Result<(), Self::ApplyError> {
        context.provide(Arc::new(OperationQueryService::new(QueryView {
            core: host.core.clone(),
            generation: context.cancellation(),
        })))?;
        let host = host.clone();
        context.defer("operation query owner", move || async move {
            drop(host);
            Ok::<_, Infallible>(())
        })?;
        Ok(())
    }
}
