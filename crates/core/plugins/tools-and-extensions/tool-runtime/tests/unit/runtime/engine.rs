//! Finite failure seam for a panic escaping the actual owned future's Drop.
//! Real SDK-contained callback/destructor panics are covered separately.
use super::*;
use crate::runtime_unit_support::limits;
use codeagent_plugin_observability_service::{
    OperationRecordLimits, OperationRecordsHost, OperationRecordsPlugin,
};
use cordis_plugin_sdk::ServiceVisibility;
use cordis_plugin_sdk::sdk::PropertyContextExt;
use observability_service_contracts::OperationQueryService;
use std::{num::NonZeroUsize, sync::atomic::AtomicUsize};
struct PanicsOnDrop(Arc<AtomicUsize>);
impl Future for PanicsOnDrop {
    type Output = ();
    fn poll(self: Pin<&mut Self>, _: &mut TaskContext<'_>) -> Poll<()> {
        Poll::Pending
    }
}
impl Drop for PanicsOnDrop {
    fn drop(&mut self) {
        self.0.fetch_add(1, Ordering::SeqCst);
        panic!("controlled owned-future destructor panic");
    }
}

#[tokio::test]
async fn owned_future_panic_is_observed_after_drop_and_does_not_skip_permit_release() {
    let n = |v| NonZeroUsize::new(v).unwrap();
    let recording = Arc::new(
        OperationRecordsHost::new(OperationRecordLimits {
            max_operations: n(16),
            max_active: n(8),
            max_marks: n(8),
            max_query: n(16),
            max_storage_bytes: n(65536),
        })
        .unwrap(),
    );
    let runtime = cordis_plugin_sdk::Runtime::new(tokio::runtime::Handle::current());
    let context = runtime.context();
    let publication = context
        .plugin(OperationRecordsPlugin, recording.clone())
        .await
        .unwrap();
    let query = context
        .reflect()
        .get::<OperationQueryService>(ServiceVisibility::Published)
        .ok()
        .flatten()
        .unwrap();
    let authority = Arc::new(ToolAuthority::new());
    let host = super::super::owner::ToolRuntimeHost::new(
        Arc::clone(&authority),
        limits(1),
        tokio::runtime::Handle::current(),
        recording.recorder(),
    )
    .unwrap();
    let permit = host
        .inner
        .reserve_notification_prefix(Arc::new(()), &AtomicBool::new(false))
        .unwrap();
    let observation = host
        .inner
        .diagnostics
        .notification(RuntimeNotificationKind::Result, None);
    let reference = observation.reference().unwrap();
    let destroyed = Arc::new(AtomicUsize::new(0));
    let tail = NotificationTail {
        future: Some(Box::pin(PanicsOnDrop(destroyed.clone()))),
        permit: Some(permit),
        observation,
        outcome: Arc::new(Mutex::new(RecordedNotificationOutcome::Timeout)),
        settled: false,
    };
    assert_eq!(host.active_notifications(), 1);
    drop(tail);
    assert_eq!(destroyed.load(Ordering::SeqCst), 1);
    assert_eq!(host.active_notifications(), 0);
    let record = query.lookup(&reference).unwrap().unwrap();
    assert_eq!(
        record.end.unwrap().completion.outcome,
        OperationOutcome::Panic
    );
    assert!(
        record
            .marks
            .iter()
            .any(|m| m.fact == OperationFact::Notification(RecordedNotificationOutcome::Panicked))
    );
    publication.dispose().await.unwrap();
}
