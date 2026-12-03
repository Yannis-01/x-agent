use super::{Factory, Plugin};
use cordis_plugin_sdk::{FiberState, PluginRunContext, Runtime};
use std::{
    convert::Infallible,
    fs::{File, OpenOptions},
    sync::Arc,
    time::Duration,
};
use tokio::{sync::Notify, time::timeout};

struct PendingPlugin;

struct Config {
    _instance_lock: File,
    entered: Arc<Notify>,
}

impl Plugin for PendingPlugin {
    type Config = Config;
    type Input = Config;
    type PrepareError = Infallible;
    type ApplyError = Infallible;

    fn name(&self) -> &str {
        "fixture.pending_identity"
    }

    fn prepare(&self, config: Config) -> Result<Config, Infallible> {
        Ok(config)
    }

    async fn apply(&self, _: PluginRunContext, config: &Config) -> Result<(), Infallible> {
        config.entered.notify_one();
        std::future::pending().await
    }
}

/// UT for disposing a Fiber when the caller abandons its activation wait.
#[tokio::test]
async fn ut_cancelled_activation_releases_the_instance_lock() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("service.lock");
    let instance_lock = OpenOptions::new()
        .create_new(true)
        .read(true)
        .write(true)
        .open(&path)
        .unwrap();
    instance_lock.try_lock().unwrap();
    let entered = Arc::new(Notify::new());
    let config = Config {
        _instance_lock: instance_lock,
        entered: entered.clone(),
    };
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let context = runtime.context();
    let host = context.clone();
    let activation =
        tokio::spawn(async move { Factory.activate(&host, PendingPlugin, config).await });
    let deadline = Duration::from_secs(3);
    timeout(deadline, entered.notified()).await.unwrap();
    let fiber = context
        .registry()
        .fibers_of::<PendingPlugin>()
        .pop()
        .unwrap();
    assert_eq!(fiber.state().state, FiberState::Loading);

    activation.abort();
    assert!(matches!(activation.await, Err(error) if error.is_cancelled()));
    timeout(deadline, async {
        loop {
            let state = fiber.state();
            if state.state == FiberState::Disposed {
                break;
            }
            fiber.wait_state(state.revision).await.unwrap();
        }
    })
    .await
    .expect("abandoning activation should dispose the Fiber");
    OpenOptions::new()
        .read(true)
        .write(true)
        .open(&path)
        .unwrap()
        .try_lock()
        .unwrap();
}
