//! Publish the real Session store's tool-recording port. Retired views admit no
//! new calls; already-admitted exact pairs can still finish on their owned store.
use crate::storage::SqliteStore;
use crate::tool_recording::ToolRecordingStoreService;
use crate::tool_recording::*;
use cordis_plugin_sdk::{
    GenerationCancellation, InjectSpec, Plugin, PluginRunContext, ResourceError, Service,
};
use std::{convert::Infallible, sync::Arc};

pub struct ToolRecordingStorePlugin;
impl Plugin for ToolRecordingStorePlugin {
    type Config = SqliteStore;
    type Input = SqliteStore;
    type PrepareError = Infallible;
    type ApplyError = ResourceError;
    fn name(&self) -> &str {
        ToolRecordingStoreService::NAME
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
        context.provide(Arc::new(ToolRecordingStoreService::new(Managed {
            store: store.clone(),
            generation: context.cancellation(),
        })))?;
        Ok(())
    }
}
struct Managed {
    store: SqliteStore,
    generation: GenerationCancellation,
}
impl ToolRecordingStore for Managed {
    fn record_tool_call(
        &self,
        call: &ToolCallRecord,
    ) -> Result<ToolRecordAdmission, ToolRecordingError> {
        if self.generation.is_cancelled() {
            return Err(ToolRecordingError::Unavailable);
        }
        ToolRecordingStore::record_tool_call(&self.store, call)
    }
    fn record_tool_result(
        &self,
        call: &ToolCallRecord,
        result: &ToolResultRecord,
    ) -> Result<(), ToolRecordingError> {
        self.store.record_tool_result(call, result)
    }
    fn read_tool_record(
        &self,
        position: &ToolRecordPosition,
    ) -> Result<Option<ToolRecordEntry>, ToolRecordingError> {
        self.store.read_tool_record(position)
    }
}
