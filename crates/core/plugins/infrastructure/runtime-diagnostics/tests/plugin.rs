use agent_runtime_contracts::recovery::RuntimeStorageFault;
use agent_runtime_contracts::services::{
    PrimaryStorageHealth, PrimaryStorageService, PrimaryWatchSettings,
};
use codeagent_plugin_runtime_diagnostics::PrimaryWatchPlugin;
use cordis_plugin_sdk::{
    FiberState, InjectSpec, Plugin, PluginRunContext, PreparedPlugin, Runtime,
};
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
    type Config = Arc<dyn PrimaryStorageHealth>;
    type Input = Self::Config;
    type PrepareError = Infallible;
    type ApplyError = io::Error;
    fn name(&self) -> &str {
        "tests.primary"
    }
    fn prepare(&self, input: Self::Config) -> Result<Self::Input, Infallible> {
        Ok(input)
    }
    fn inject(&self, _: &Self::Input) -> InjectSpec {
        InjectSpec::none()
    }
    async fn apply(&self, ctx: PluginRunContext, backend: &Self::Input) -> io::Result<()> {
        ctx.provide(Arc::new(PrimaryStorageService(backend.clone())))
            .map_err(io::Error::other)?;
        Ok(())
    }
}

#[tokio::test]
async fn replacing_primary_storage_does_not_stop_the_process_wide_jobs() {
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let ctx = runtime.context();
    let storage = ctx
        .spawn(PreparedPlugin::prepare(PublishPrimary, Arc::new(HealthyStore)).unwrap())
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
        .spawn(PreparedPlugin::prepare(PublishPrimary, Arc::new(HealthyStore)).unwrap())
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

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_fault_query_completing_after_retirement_cannot_stop_replacement_jobs() {
    struct BlockedFault {
        entered: std::sync::Mutex<Option<tokio::sync::oneshot::Sender<()>>>,
        release: std::sync::Mutex<std::sync::mpsc::Receiver<()>>,
    }
    impl PrimaryStorageHealth for BlockedFault {
        fn runtime_fault(&self) -> Option<RuntimeStorageFault> {
            if let Some(entered) = self.entered.lock().unwrap().take() {
                let _ = entered.send(());
                self.release.lock().unwrap().recv().unwrap();
            }
            Some(RuntimeStorageFault::Corrupt)
        }
        fn probe_runtime_schema(&self) {}
    }
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let ctx = runtime.context();
    let (entered, waiting) = tokio::sync::oneshot::channel();
    let (release, released) = std::sync::mpsc::channel();
    let storage = ctx
        .spawn(
            PreparedPlugin::prepare(
                PublishPrimary,
                Arc::new(BlockedFault {
                    entered: std::sync::Mutex::new(Some(entered)),
                    release: std::sync::Mutex::new(released),
                }),
            )
            .unwrap(),
        )
        .await
        .unwrap();
    let (_shutdown, shutdown_signal) = watch::channel(false);
    let (stop_primary, stopped) = watch::channel(false);
    let watcher = ctx
        .spawn(
            PreparedPlugin::prepare(
                PrimaryWatchPlugin,
                PrimaryWatchSettings {
                    lease: Arc::new(File::open(std::env::current_exe().unwrap()).unwrap()),
                    shutdown: shutdown_signal,
                    stop_primary,
                    report: Arc::new(|_| async {}.boxed()),
                },
            )
            .unwrap(),
        )
        .await
        .unwrap();
    tokio::time::timeout(Duration::from_secs(3), waiting)
        .await
        .unwrap()
        .unwrap();
    let retirement = watcher.dispose();
    tokio::pin!(retirement);
    tokio::select! {
        _ = tokio::time::sleep(Duration::from_secs(3)) => panic!("watcher did not begin retirement"),
        result = &mut retirement => panic!("fault query was not drained: {result:?}"),
        () = async { while watcher.state().state != FiberState::Unloading { tokio::task::yield_now().await; } } => {},
    }
    release.send(()).unwrap();
    tokio::time::timeout(Duration::from_secs(3), retirement)
        .await
        .unwrap()
        .unwrap();
    assert!(!*stopped.borrow());
    storage.dispose().await.unwrap();
}
