use super::*;
use crate::runtime_unit_support::limits;
use cordis_plugin_sdk::ServiceVisibility;
use cordis_plugin_sdk::sdk::PropertyContextExt;
use observability_service_contracts::{OperationKind, OperationOutcome, RuntimeResourceKind};
use std::sync::Barrier;
use tool_execution_contracts::ToolAuthority;

#[tokio::test]
async fn the_host_gate_orders_seal_against_a_waiting_prefix_and_preserves_terminal_registry_claims()
{
    let authority = ToolAuthority::new();
    let host = ToolRuntimeHost::new(
        authority.verifier(),
        limits(1),
        Handle::current(),
        crate::runtime_unit_support::test_recorder(),
    )
    .unwrap();
    let generation = Arc::new(());
    let sealed = Arc::new(AtomicBool::new(false));
    let ready = Arc::new(Barrier::new(2));
    let locked = host.inner.state.lock().unwrap();
    let (inner, g, s, r) = (
        host.inner.clone(),
        generation.clone(),
        sealed.clone(),
        ready.clone(),
    );
    let waiting = std::thread::spawn(move || {
        r.wait();
        inner.reserve_notification_prefix(g, &s)
    });
    ready.wait();
    sealed.store(true, Ordering::Release);
    drop(locked);
    assert!(waiting.join().unwrap().is_err());
    assert_eq!(host.active_notifications(), 0);
    host.inner.drain_generation(&generation).await.unwrap();
    assert!(
        host.inner
            .reserve_committed_notification(generation.clone(), &sealed, false)
            .is_err()
    );
    let terminal = host
        .inner
        .reserve_committed_notification(generation.clone(), &sealed, true)
        .unwrap();
    assert_eq!(host.active_notifications(), 1);
    drop(terminal);
    let replacement = host
        .inner
        .reserve_notification_prefix(Arc::new(()), &AtomicBool::new(false))
        .unwrap();
    assert_eq!(host.active_notifications(), 1);
    drop(replacement);
    host.inner.drain_generation(&generation).await.unwrap();
}

#[tokio::test]
async fn prefix_to_tail_transfer_retains_one_owner_and_does_not_release_on_saturation() {
    let authority = ToolAuthority::new();
    let mut config = limits(1);
    config.max_notification_tasks = NonZeroUsize::new(1).unwrap();
    let host = ToolRuntimeHost::new(
        authority.verifier(),
        config,
        Handle::current(),
        crate::runtime_unit_support::test_recorder(),
    )
    .unwrap();
    let generation = Arc::new(());
    let sealed = AtomicBool::new(false);
    let tail = host
        .inner
        .reserve_committed_notification(generation.clone(), &sealed, false)
        .unwrap();
    let prefix = host
        .inner
        .reserve_notification_prefix(generation.clone(), &sealed)
        .unwrap();
    assert_eq!(host.active_notifications(), 2);
    assert_eq!(
        prefix.retain_tail(),
        Err(RecordedNotificationRejection::Capacity)
    );
    assert_eq!(host.active_notifications(), 2);
    assert!(
        host.inner
            .reserve_notification_prefix(generation.clone(), &sealed)
            .is_err()
    );
    drop(tail);
    assert!(prefix.retain_tail().is_ok());
    assert_eq!(host.active_notifications(), 1);
    let prefix_again = host
        .inner
        .reserve_notification_prefix(generation.clone(), &sealed)
        .unwrap();
    assert_eq!(host.active_notifications(), 2);
    drop(prefix_again);
    drop(prefix);
    host.inner.drain_generation(&generation).await.unwrap();
}

#[tokio::test]
async fn actual_notification_claim_branches_preserve_distinct_rejection_causes() {
    let authority = ToolAuthority::new();
    let mut config = limits(1);
    config.max_notification_tasks = NonZeroUsize::new(1).unwrap();
    let host = ToolRuntimeHost::new(
        authority.verifier(),
        config,
        Handle::current(),
        crate::runtime_unit_support::test_recorder(),
    )
    .unwrap();
    let generation = Arc::new(());
    let sealed = AtomicBool::new(true);
    assert!(matches!(
        host.inner
            .reserve_notification_prefix(generation.clone(), &sealed),
        Err(RecordedNotificationRejection::Closed)
    ));
    sealed.store(false, Ordering::Release);
    let permit = host
        .inner
        .reserve_notification_prefix(generation.clone(), &sealed)
        .unwrap();
    assert!(matches!(
        host.inner
            .reserve_notification_prefix(generation.clone(), &sealed),
        Err(RecordedNotificationRejection::Capacity)
    ));
    drop(permit);
    host.inner.state.lock().unwrap().next = u64::MAX;
    assert!(matches!(
        host.inner
            .reserve_notification_prefix(generation.clone(), &sealed),
        Err(RecordedNotificationRejection::Exhausted)
    ));
    let poisoned = host.inner.clone();
    assert!(
        std::thread::spawn(move || {
            let _state = poisoned.state.lock().unwrap();
            panic!("controlled Runtime state poison");
        })
        .join()
        .is_err()
    );
    assert!(matches!(
        host.inner.reserve_notification_prefix(generation, &sealed),
        Err(RecordedNotificationRejection::Unavailable)
    ));
}

#[tokio::test]
async fn diagnostic_sampling_never_waits_on_runtime_state_or_fills_a_busy_sample_with_zeros() {
    use codeagent_plugin_observability_service::{
        OperationRecordLimits, OperationRecordsHost, OperationRecordsPlugin,
    };
    use observability_service_contracts::OperationQueryService;
    let n = |v| NonZeroUsize::new(v).unwrap();
    let recording = Arc::new(
        OperationRecordsHost::new(OperationRecordLimits {
            max_operations: n(8),
            max_active: n(8),
            max_marks: n(8),
            max_query: n(8),
            max_storage_bytes: n(65536),
        })
        .unwrap(),
    );
    let runtime = cordis_plugin_sdk::Runtime::new(Handle::current());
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
    let authority = ToolAuthority::new();
    let host = ToolRuntimeHost::new(
        authority.verifier(),
        limits(1),
        Handle::current(),
        recording.recorder(),
    )
    .unwrap();
    let span = host
        .inner
        .diagnostics
        .root(OperationKind::ResourceChange(RuntimeResourceKind::Call));
    let reference = span.reference().unwrap();
    let locked = host.inner.state.lock().unwrap();
    let (entered, saw_entered) = std::sync::mpsc::channel();
    let (completed, saw_completed) = std::sync::mpsc::channel();
    let sampling = host.inner.clone();
    let worker = std::thread::spawn(move || {
        entered.send(()).unwrap();
        sampling.snapshot_into(&span);
        span.outcome(OperationOutcome::Success);
        completed.send(()).unwrap();
    });
    saw_entered.recv_timeout(Duration::from_secs(2)).unwrap();
    let no_wait = saw_completed.recv_timeout(Duration::from_secs(2)).is_ok();
    drop(locked);
    worker.join().unwrap();
    assert!(
        no_wait,
        "sample must complete before the held business lock is released"
    );
    let record = query.lookup(&reference).unwrap().unwrap();
    assert!(
        record.marks.is_empty(),
        "unavailable sample has no invented zero counters"
    );
    publication.dispose().await.unwrap();
}
