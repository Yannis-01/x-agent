use super::*;
use crate::executor::worker_termination::{StopSignal, WorkerTermination};
use codeagent_plugin_sandbox_isolation::worker_host::WorkerHostPlugin;
use cordis_plugin_sdk::sdk::PropertyContextExt as _;
use cordis_plugin_sdk::{PreparedPlugin, Runtime};
use tokio::sync::{oneshot, watch};

#[tokio::test]
async fn drain_waits_for_a_launch_to_register_and_reap_its_worker() {
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let ctx = runtime.context();
    let host = ctx
        .spawn(PreparedPlugin::prepare(WorkerHostPlugin, ()).unwrap())
        .await
        .unwrap();
    let executor = ctx
        .spawn(PreparedPlugin::prepare(ExecutorPlugin, ()).unwrap())
        .await
        .unwrap();
    // Observe backend cancellation while a launch lease is registering during retirement.
    let service = ctx
        .reflect()
        .get::<ExecutorService>(cordis_plugin_sdk::ServiceVisibility::Published)
        .unwrap()
        .unwrap();
    let lease = service.begin_launch().unwrap();
    let (stop, requested) = oneshot::channel();
    let stop = Arc::new(StopSignal::new(stop));
    let (complete, observed) = watch::channel(None);

    let closing = tokio::spawn(async move { executor.dispose().await.unwrap() });
    service.cancellation.cancelled().await;
    assert!(!closing.is_finished());

    lease.register(WorkerTermination::new(&stop, observed));
    drop(lease);
    tokio::time::timeout(Duration::from_secs(2), requested)
        .await
        .unwrap()
        .unwrap();
    assert!(!closing.is_finished());
    complete.send_replace(Some(Ok(())));
    assert!(closing.await.unwrap().cleanup_failures.is_empty());
    host.dispose().await.unwrap();
}
