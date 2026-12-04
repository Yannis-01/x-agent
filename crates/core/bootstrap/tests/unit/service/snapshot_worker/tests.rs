use super::*;
use codeagent_plugin_session_management::storage::SqliteStore;
use context_management_contracts::{
    SnapshotCaptureError, SnapshotCaptureReceipt, SnapshotCaptureRequest, SnapshotTrigger,
};
use cordis_rs::sdk::PropertyContextExt as _;
use cordis_rs::{FiberHandle, PreparedPlugin, Runtime};
use std::sync::atomic::{AtomicUsize, Ordering};
use tracing::{Event, Level, Subscriber};
use tracing_subscriber::{Layer, layer::Context, prelude::*, registry::Registry};

#[tokio::test]
async fn maintenance_preserves_the_wakeup_for_a_pending_snapshot() {
    let directory = tempfile::tempdir().unwrap();
    let lock = Arc::new(File::create_new(directory.path().join("instance.lock")).unwrap());
    let writes = DetachedWrites::default();
    let wake = Arc::new(Notify::new());
    let notified = wake.clone();
    let store = SqliteStore::open_in_memory()
        .unwrap()
        .with_snapshot_thresholds(1, 4096)
        .unwrap()
        .with_snapshot_commit_notifier(move || notified.notify_one())
        .unwrap();
    store.create_legacy_local_session("pending").unwrap();
    let (stop, signal) = watch::channel(false);
    let (backend, fiber) = capture_service(Arc::new(store.clone())).await;
    let worker = start(backend, wake, signal, lock, writes.clone());
    append(&store, "first");
    tokio::time::timeout(Duration::from_secs(1), wait_for_pending_check(&store))
        .await
        .unwrap();

    writes.pause();
    writes.wait_for_idle().await;
    append(&store, "during-maintenance");
    assert!(
        tokio::time::timeout(Duration::from_millis(250), wait_for_pending_check(&store))
            .await
            .is_err()
    );
    assert_eq!(store.pending_snapshot_sessions("").unwrap(), ["pending"]);

    // 保留已收到的工作，退出后不依赖两秒一次的兜底扫描。
    writes.resume();
    tokio::time::timeout(Duration::from_secs(1), wait_for_pending_check(&store))
        .await
        .unwrap();
    writes.pause();
    writes.wait_for_idle().await;
    append(&store, "before-shutdown");
    stop.send(true).unwrap();
    tokio::time::timeout(Duration::from_secs(1), worker)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(store.pending_snapshot_sessions("").unwrap(), ["pending"]);
    fiber.dispose().await.unwrap();
}

async fn capture_service(
    backend: Arc<dyn SnapshotCapture>,
) -> (Arc<SnapshotCaptureService>, FiberHandle) {
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let context = runtime.context();
    let prepared = PreparedPlugin::prepare(SnapshotCapturePlugin, backend).unwrap();
    let fiber = context.spawn(prepared).await.unwrap();
    // The snapshot worker start() interface takes Arc<SnapshotCaptureService>.
    (
        context
            .reflect()
            .get(cordis_rs::ServiceVisibility::Published)
            .unwrap()
            .unwrap(),
        fiber,
    )
}

struct SelectedBackend(AtomicUsize);

impl SnapshotCapture for SelectedBackend {
    fn capture(
        &self,
        request: SnapshotCaptureRequest<'_>,
    ) -> Result<Option<SnapshotCaptureReceipt>, SnapshotCaptureError> {
        self.0.fetch_add(1, Ordering::Relaxed);
        Ok(Some(SnapshotCaptureReceipt {
            snapshot_id: request.snapshot_id.into(),
            last_sequence: 5,
            schema_version: request.schema_version.into(),
        }))
    }

    fn pending_sessions(&self, _after: &str) -> Result<Vec<String>, SnapshotCaptureError> {
        Ok(Vec::new())
    }

    fn check_pending(
        &self,
        _session_id: &str,
        _schema_version: &str,
    ) -> Result<bool, SnapshotCaptureError> {
        Ok(false)
    }
}

#[tokio::test]
async fn capture_routes_to_the_selected_backend_and_rejects_a_retired_generation() {
    let selected = Arc::new(SelectedBackend(AtomicUsize::new(0)));
    let (service, fiber) = capture_service(selected.clone()).await;
    let request = SnapshotCaptureRequest {
        session_id: "pending",
        snapshot_id: "final",
        schema_version: "v1",
        trigger: SnapshotTrigger::Shutdown,
        created_at: "2026-11-23T00:00:00Z",
    };

    assert_eq!(service.capture(request).unwrap().unwrap().last_sequence, 5);
    fiber.dispose().await.unwrap();

    assert_eq!(
        service.capture(request),
        Err(SnapshotCaptureError::Unavailable)
    );
    assert_eq!(
        service.pending_sessions(""),
        Err(SnapshotCaptureError::Unavailable)
    );
    assert_eq!(selected.0.load(Ordering::Relaxed), 1);
}

fn append(store: &SqliteStore, id: &str) {
    store
        .append_event(
            id,
            "pending",
            None,
            "Fixture",
            1,
            Some("{}"),
            "44136fa355b3678a1146ad16f7e8649e94fb4fc21fe77e8310c060f61caaff8a",
            None,
            "2026-11-23T00:00:00Z",
        )
        .unwrap();
}

async fn wait_for_pending_check(store: &SqliteStore) {
    while !store.pending_snapshot_sessions("").unwrap().is_empty() {
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}

struct Warnings(Arc<AtomicUsize>);

impl<S: Subscriber> Layer<S> for Warnings {
    fn on_event(&self, event: &Event<'_>, _: Context<'_, S>) {
        let metadata = event.metadata();
        assert_eq!(metadata.target(), "codeagent_observability");
        assert_eq!(*metadata.level(), Level::WARN);
        assert!(metadata.fields().field("elapsed_ms").is_some());
        self.0.fetch_add(1, Ordering::Relaxed);
    }
}

#[test]
fn only_a_published_snapshot_strictly_over_two_seconds_warns() {
    let warnings = Arc::new(AtomicUsize::new(0));
    tracing::subscriber::with_default(Registry::default().with(Warnings(warnings.clone())), || {
        report_completion(false, Duration::from_secs(3));
        report_completion(true, Duration::from_millis(1999));
        report_completion(true, Duration::from_secs(2));
        assert_eq!(warnings.load(Ordering::Relaxed), 0);
        report_completion(true, Duration::from_millis(2001));
    });
    assert_eq!(warnings.load(Ordering::Relaxed), 1);
}
