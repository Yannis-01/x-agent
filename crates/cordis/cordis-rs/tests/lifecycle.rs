use cordis_rs::{FiberState, InjectSpec, Plugin, PluginRunContext, PreparedPlugin, Runtime};
use std::{
    convert::Infallible,
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
    time::Duration,
};
use tokio::{runtime::Handle, time::timeout};

struct Counter(Arc<AtomicUsize>);

impl Plugin for Counter {
    type Config = ();
    type Input = ();
    type PrepareError = Infallible;
    type ApplyError = Infallible;

    fn name(&self) -> &str {
        "counter"
    }

    fn prepare(&self, (): ()) -> Result<(), Infallible> {
        Ok(())
    }

    fn inject(&self, (): &()) -> InjectSpec {
        InjectSpec::default()
    }

    async fn apply(&self, _ctx: PluginRunContext, (): &()) -> Result<(), Infallible> {
        self.0.fetch_add(1, Ordering::SeqCst);
        Ok(())
    }
}

#[tokio::test]
async fn dropping_a_handle_keeps_the_fiber_resident_and_disposal_shares_terminal_state() {
    let runtime = Runtime::new(Handle::current());
    let applications = Arc::new(AtomicUsize::new(0));
    let first = runtime
        .context()
        .spawn(PreparedPlugin::prepare(Counter(applications.clone()), ()).unwrap())
        .await
        .unwrap();
    let second = runtime
        .context()
        .spawn(PreparedPlugin::prepare(Counter(applications.clone()), ()).unwrap())
        .await
        .unwrap();
    assert_ne!(first.id(), second.id());

    drop(first.clone());
    assert_eq!(first.settle().await.unwrap().state, FiberState::Active);
    assert_eq!(applications.load(Ordering::SeqCst), 2);

    let (one, two) = timeout(Duration::from_secs(2), async {
        tokio::join!(first.dispose(), first.dispose())
    })
    .await
    .expect("并发终止必须共同收敛");
    assert_eq!(one.unwrap().final_snapshot.state, FiberState::Disposed);
    assert_eq!(two.unwrap().final_snapshot.state, FiberState::Disposed);
    assert_eq!(second.state().state, FiberState::Active);
    second.dispose().await.unwrap();
}

#[tokio::test]
async fn restart_keeps_fiber_id_and_swap_creates_a_successor() {
    let runtime = Runtime::new(Handle::current());
    let applications = Arc::new(AtomicUsize::new(0));
    let first = runtime
        .context()
        .spawn(PreparedPlugin::prepare(Counter(applications.clone()), ()).unwrap())
        .await
        .unwrap();
    let initial = first.state();
    let restarted = first.restart().await.unwrap();
    assert_eq!(initial.fiber_id, restarted.fiber_id);
    assert_ne!(initial.generation_id, restarted.generation_id);

    let successor = first
        .replace_instance(PreparedPlugin::prepare(Counter(applications.clone()), ()).unwrap())
        .await
        .unwrap();
    assert_ne!(first.id(), successor.id());
    assert_eq!(first.state().state, FiberState::Disposed);
    assert_eq!(successor.state().state, FiberState::Active);
    assert_eq!(applications.load(Ordering::SeqCst), 3);
    successor.dispose().await.unwrap();
}

#[path = "lifecycle/convergence.rs"]
mod convergence;

#[path = "lifecycle/configuration.rs"]
mod configuration;

#[path = "lifecycle/shutdown.rs"]
mod shutdown;

#[path = "lifecycle/preparation_boundaries.rs"]
mod preparation_boundaries;

#[path = "lifecycle/mixed_waits.rs"]
mod mixed_waits;
