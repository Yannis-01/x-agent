use codeagent_plugin_observability_service::{Factory, StorageTelemetryPlugin};
use cordis_plugin_sdk::Runtime;
use cordis_plugin_sdk::sdk::PropertyContextExt as _;
use core_contracts::WriteTransactionOutcome;
use observability_service_contracts::services::{StorageTelemetryService, WriteTelemetrySink};
use std::{
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
    time::Duration,
};
#[tokio::test]
async fn retirement_stops_forwarding_samples_without_changing_the_completed_write() {
    let recorded = Arc::new(AtomicUsize::new(0));
    let seen = recorded.clone();
    let sink: WriteTelemetrySink = Arc::new(move |_, _| {
        seen.fetch_add(1, Ordering::SeqCst);
    });
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let ctx = runtime.context();
    let activation = Factory
        .activate(&ctx, StorageTelemetryPlugin, Some(sink))
        .await
        .unwrap();
    let service = ctx
        .reflect()
        .get::<StorageTelemetryService>(cordis_plugin_sdk::ServiceVisibility::Published)
        .unwrap()
        .unwrap();
    service.record(Duration::ZERO, WriteTransactionOutcome::Ok);
    assert_eq!(recorded.load(Ordering::SeqCst), 1);
    activation.deactivate().await.unwrap();
    service.record(Duration::ZERO, WriteTransactionOutcome::Ok);
    assert_eq!(recorded.load(Ordering::SeqCst), 1);
    assert!(!service.accepts_samples());
}
