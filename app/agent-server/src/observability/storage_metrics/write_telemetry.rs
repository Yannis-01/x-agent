pub(crate) use agent_observability::StorageTelemetryPlugin;
pub(crate) use agent_service_contracts::{StorageTelemetryService, WriteTelemetrySink};
use agent_storage_sqlite::SqliteStore;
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
