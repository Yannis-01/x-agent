use cordis_rs::{
    CleanupFailureKind, EffectHandle, Event, EventRouting, FiberState, InjectSpec, Listener,
    ListenerOptions, Plugin, PluginRunContext, PreparedPlugin, ResourceError, Runtime,
};
use std::convert::Infallible;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::runtime::Handle;
use tokio::sync::Notify;
use tokio::time::timeout;

#[path = "event_lifecycle/publication.rs"]
mod publication;

#[path = "event_lifecycle/wait_cycles.rs"]
mod wait_cycles;

struct Signal;

impl Event for Signal {
    const NAME: &'static str = "event-lifecycle.signal";
    type Args = usize;
    type Output = ();
}

struct TestPlugin {
    registered: Notify,
    commit: Notify,
    observed: AtomicUsize,
    self_remove_guarded: AtomicBool,
    handle: Mutex<Option<EffectHandle>>,
}

impl Default for TestPlugin {
    fn default() -> Self {
        Self {
            registered: Notify::new(),
            commit: Notify::new(),
            observed: AtomicUsize::new(0),
            self_remove_guarded: AtomicBool::new(false),
            handle: Mutex::new(None),
        }
    }
}

struct Probe(Arc<TestPlugin>);

impl Plugin for Probe {
    type Config = ();
    type Input = ();
    type PrepareError = Infallible;
    type ApplyError = ResourceError;

    fn name(&self) -> &str {
        "event-lifecycle.probe"
    }

    fn prepare(&self, config: Self::Config) -> Result<Self::Input, Self::PrepareError> {
        Ok(config)
    }

    fn inject(&self, _input: &Self::Input) -> InjectSpec {
        InjectSpec::default()
    }

    async fn apply(&self, ctx: PluginRunContext, _: &Self::Input) -> Result<(), Self::ApplyError> {
        let fixture = self.0.clone();
        let listener = ctx.listen(
            ListenerOptions::global(),
            Listener::<Signal>::observer(move |_, value| {
                let fixture = fixture.clone();
                async move {
                    fixture.observed.fetch_add(value, Ordering::SeqCst);
                    if value == 2 {
                        let handle = fixture.handle.lock().unwrap().clone().unwrap();
                        let error = handle.dispose().await.unwrap_err();
                        fixture.self_remove_guarded.store(
                            matches!(error.kind(), CleanupFailureKind::RecursiveWait),
                            Ordering::SeqCst,
                        );
                    }
                    Ok(())
                }
            }),
        )?;
        *self.0.handle.lock().unwrap() = Some(listener);
        self.0.registered.notify_one();
        self.0.commit.notified().await;
        Ok(())
    }
}

#[tokio::test]
async fn event_publication_waits_for_apply_and_withdrawal_rejects_self_wait() {
    let runtime = Runtime::new(Handle::current());
    let root = runtime.context();
    let fixture = Arc::new(TestPlugin::default());
    let spawn = tokio::spawn({
        let root = root.clone();
        let fixture = fixture.clone();
        async move {
            let prepared = PreparedPlugin::prepare(Probe(fixture), ()).unwrap();
            root.spawn(prepared).await.unwrap()
        }
    });
    timeout(Duration::from_secs(1), fixture.registered.notified())
        .await
        .unwrap();
    root.notify_serial::<Signal>(EventRouting::GlobalOnly, 1)
        .await
        .unwrap();
    assert_eq!(fixture.observed.load(Ordering::SeqCst), 0);

    fixture.commit.notify_one();
    let fiber = timeout(Duration::from_secs(1), spawn)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(fiber.state().state, FiberState::Active);
    timeout(
        Duration::from_secs(1),
        root.notify_serial::<Signal>(EventRouting::GlobalOnly, 2),
    )
    .await
    .unwrap()
    .unwrap();
    assert!(fixture.self_remove_guarded.load(Ordering::SeqCst));

    let effect = fixture.handle.lock().unwrap().take().unwrap();
    effect.dispose().await.unwrap();
    root.notify_serial::<Signal>(EventRouting::GlobalOnly, 4)
        .await
        .unwrap();
    assert_eq!(fixture.observed.load(Ordering::SeqCst), 2);
    fiber.dispose().await.unwrap();
}

#[derive(Default)]
struct CancellationProbe {
    entered: Notify,
    exited: AtomicBool,
}

struct CooperativeListener(Arc<CancellationProbe>);

impl Plugin for CooperativeListener {
    type Config = ();
    type Input = ();
    type PrepareError = Infallible;
    type ApplyError = ResourceError;

    fn name(&self) -> &str {
        "event-lifecycle.cooperative"
    }

    fn prepare(&self, config: Self::Config) -> Result<Self::Input, Self::PrepareError> {
        Ok(config)
    }

    fn inject(&self, _: &Self::Input) -> InjectSpec {
        InjectSpec::default()
    }

    async fn apply(&self, ctx: PluginRunContext, _: &Self::Input) -> Result<(), Self::ApplyError> {
        let probe = self.0.clone();
        ctx.listen(
            ListenerOptions::global(),
            Listener::<Signal>::observer(move |listener, _| {
                let probe = probe.clone();
                async move {
                    probe.entered.notify_one();
                    listener.cancelled().await;
                    probe.exited.store(true, Ordering::SeqCst);
                    Ok(())
                }
            }),
        )?;
        Ok(())
    }
}

#[tokio::test]
async fn disposing_a_fiber_signals_and_drains_started_event_callbacks() {
    let runtime = Runtime::new(Handle::current());
    let root = runtime.context();
    let probe = Arc::new(CancellationProbe::default());
    let fiber = root
        .spawn(PreparedPlugin::prepare(CooperativeListener(probe.clone()), ()).unwrap())
        .await
        .unwrap();
    let emitting = tokio::spawn(async move {
        root.notify_serial::<Signal>(EventRouting::GlobalOnly, 1)
            .await
    });
    timeout(Duration::from_secs(1), probe.entered.notified())
        .await
        .unwrap();
    timeout(Duration::from_secs(1), fiber.dispose())
        .await
        .unwrap()
        .unwrap();
    assert!(probe.exited.load(Ordering::SeqCst));
    emitting.await.unwrap().unwrap();
}

#[derive(Default)]
struct SnapshotProbe {
    first_entered: Notify,
    release_first: Notify,
    second_calls: AtomicUsize,
    second_capture_released: AtomicBool,
}

struct MarkSecondDrop(Arc<SnapshotProbe>);

impl Drop for MarkSecondDrop {
    fn drop(&mut self) {
        self.0.second_capture_released.store(true, Ordering::SeqCst);
    }
}

struct SnapshotListener {
    probe: Arc<SnapshotProbe>,
    first: bool,
}

impl Plugin for SnapshotListener {
    type Config = ();
    type Input = ();
    type PrepareError = Infallible;
    type ApplyError = ResourceError;

    fn name(&self) -> &str {
        "event-lifecycle.snapshot"
    }

    fn prepare(&self, config: Self::Config) -> Result<Self::Input, Self::PrepareError> {
        Ok(config)
    }

    fn inject(&self, _: &Self::Input) -> InjectSpec {
        InjectSpec::default()
    }

    async fn apply(&self, ctx: PluginRunContext, _: &Self::Input) -> Result<(), Self::ApplyError> {
        let probe = self.probe.clone();
        if self.first {
            ctx.listen(
                ListenerOptions::global().priority(1),
                Listener::<Signal>::observer(move |_, _| {
                    let probe = probe.clone();
                    async move {
                        probe.first_entered.notify_one();
                        probe.release_first.notified().await;
                        Ok(())
                    }
                }),
            )?;
        } else {
            let marker = MarkSecondDrop(probe);
            ctx.listen(
                ListenerOptions::global(),
                Listener::<Signal>::observer(move |_, _| {
                    let captured = &marker;
                    captured.0.second_calls.fetch_add(1, Ordering::SeqCst);
                    async { Ok(()) }
                }),
            )?;
        }
        Ok(())
    }
}

#[tokio::test]
async fn disposing_unclaimed_listener_releases_captures_while_another_observer_blocks() {
    let runtime = Runtime::new(Handle::current());
    let root = runtime.context();
    let probe = Arc::new(SnapshotProbe::default());
    let mut fibers = Vec::new();
    for first in [true, false] {
        let prepared = PreparedPlugin::prepare(
            SnapshotListener {
                probe: probe.clone(),
                first,
            },
            (),
        )
        .unwrap();
        fibers.push(root.spawn(prepared).await.unwrap());
    }
    let dispatch = tokio::spawn(async move {
        root.notify_serial::<Signal>(EventRouting::GlobalOnly, 0)
            .await
    });
    timeout(Duration::from_secs(1), probe.first_entered.notified())
        .await
        .unwrap();
    timeout(Duration::from_secs(1), fibers[1].dispose())
        .await
        .unwrap()
        .unwrap();
    assert!(probe.second_capture_released.load(Ordering::SeqCst));
    probe.release_first.notify_one();
    dispatch.await.unwrap().unwrap();
    assert_eq!(probe.second_calls.load(Ordering::SeqCst), 0);
    fibers[0].dispose().await.unwrap();
}
