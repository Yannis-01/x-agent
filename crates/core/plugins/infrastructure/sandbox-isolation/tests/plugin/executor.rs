use codeagent_plugin_sandbox_isolation::executor::{ExecutorPlugin, ExecutorService};
use codeagent_plugin_sandbox_isolation::worker_host::WorkerHostPlugin;
use cordis_plugin_sdk::sdk::PropertyContextExt as _;
use cordis_plugin_sdk::{FiberState, PreparedPlugin, Runtime};

#[tokio::test]
async fn executor_reconverges_when_its_worker_host_is_replaced() {
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let ctx = runtime.context();
    let executor = ctx
        .spawn(PreparedPlugin::prepare(ExecutorPlugin, ()).unwrap())
        .await
        .unwrap();
    assert_eq!(executor.state().state, FiberState::Pending);
    let host = ctx
        .spawn(PreparedPlugin::prepare(WorkerHostPlugin, ()).unwrap())
        .await
        .unwrap();
    assert_eq!(executor.ready().await.unwrap().state, FiberState::Active);
    let old = ctx
        .reflect()
        .get::<ExecutorService>(cordis_plugin_sdk::ServiceVisibility::Published)
        .unwrap()
        .unwrap();
    assert!(old.is_available());

    host.dispose().await.unwrap();
    assert_eq!(executor.ready().await.unwrap().state, FiberState::Pending);
    assert!(!old.is_available());
    let next = ctx
        .spawn(PreparedPlugin::prepare(WorkerHostPlugin, ()).unwrap())
        .await
        .unwrap();
    assert_eq!(executor.ready().await.unwrap().state, FiberState::Active);
    assert!(
        ctx.reflect()
            .get::<ExecutorService>(cordis_plugin_sdk::ServiceVisibility::Published)
            .unwrap()
            .unwrap()
            .is_available()
    );
    assert!(!old.is_available());

    executor.dispose().await.unwrap();
    next.dispose().await.unwrap();
}
