use agent_background::PrimaryWatchPlugin;
use agent_contracts::recovery::RuntimeStorageFault;
use agent_service_contracts::{PrimaryStorageHealth, PrimaryStorageService, PrimaryWatchSettings};
use cordis_kernel::{ApplyContext, FiberState, InjectSpec, Plugin, PreparedPlugin, Runtime};
use futures_util::FutureExt;
use std::{convert::Infallible, fs::File, io, sync::Arc, time::Duration};
use tokio::sync::watch;

struct HealthyStore;
impl PrimaryStorageHealth for HealthyStore {
    fn runtime_fault(&self) -> Option<RuntimeStorageFault> {
        None
    }
    fn probe_runtime_schema(&self) {}
}

struct PublishPrimary;
impl Plugin for PublishPrimary {
    type Config = ();
    type Input = ();
    type PrepareError = Infallible;
    type ApplyError = io::Error;
    fn name(&self) -> &str {
        "tests.primary"
    }
    fn prepare(&self, (): ()) -> Result<(), Infallible> {
        Ok(())
    }
    fn inject(&self, (): &()) -> InjectSpec {
        InjectSpec::none()
    }
    async fn apply(&self, ctx: ApplyContext, (): &()) -> io::Result<()> {
        ctx.provide(Arc::new(PrimaryStorageService(Arc::new(HealthyStore))))
            .map_err(io::Error::other)?;
        Ok(())
    }
}

#[tokio::test]
async fn replacing_primary_storage_does_not_stop_the_process_wide_jobs() {
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let ctx = runtime.context();
    let storage = ctx
        .spawn(PreparedPlugin::prepare(PublishPrimary, ()).unwrap())
        .await
        .unwrap();
    let (shutdown, signal) = watch::channel(false);
    let (stop_primary, mut primary_stopped) = watch::channel(false);
    let watcher = ctx
        .spawn(
            PreparedPlugin::prepare(
                PrimaryWatchPlugin,
                PrimaryWatchSettings {
                    lease: Arc::new(File::open(std::env::current_exe().unwrap()).unwrap()),
                    shutdown: signal,
                    stop_primary,
                    report: Arc::new(|_| async {}.boxed()),
                },
            )
            .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(watcher.state().state, FiberState::Active);
    storage.dispose().await.unwrap();
    assert_eq!(watcher.ready().await.unwrap().state, FiberState::Pending);
    assert!(!*primary_stopped.borrow());
    let replacement = ctx
        .spawn(PreparedPlugin::prepare(PublishPrimary, ()).unwrap())
        .await
        .unwrap();
    assert_eq!(watcher.ready().await.unwrap().state, FiberState::Active);
    assert!(!*primary_stopped.borrow());
    shutdown.send_replace(true);
    tokio::time::timeout(
        Duration::from_secs(2),
        primary_stopped.wait_for(|stopped| *stopped),
    )
    .await
    .unwrap()
    .unwrap();
    watcher.dispose().await.unwrap();
    replacement.dispose().await.unwrap();
}
