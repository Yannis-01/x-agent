pub(crate) use codeagent_plugin_observability_service::StorageTelemetryPlugin;
use codeagent_plugin_session_management::storage::SqliteStore;
pub(crate) use observability_service_contracts::services::{
    StorageTelemetryService, WriteTelemetrySink,
};
use std::sync::Arc;
pub(crate) fn attach(service: &Arc<StorageTelemetryService>, store: SqliteStore) -> SqliteStore {
    if !service.accepts_samples() {
        return store;
    }
    let telemetry = Arc::downgrade(service);
    store.with_write_transaction_observer(move |elapsed, outcome| {
        if let Some(telemetry) = telemetry.upgrade() {
            telemetry.record(elapsed, outcome);
        }
    })
}
