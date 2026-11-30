#![cfg(feature = "loader")]
use cordis_rs::{
    EventScope, FiberState, InjectSpec, Plugin, PluginRunContext, PreparedPlugin, Runtime, Service,
    loader::{
        LiveGroupOutcome, LiveGroupSpec, LiveLoader, LiveLoaderError, LiveLocation, LiveNode,
        ServicePlacement,
    },
    sdk::FunctionPlugin,
};
use std::{
    convert::Infallible,
    io,
    sync::{
        Arc, Mutex,
        atomic::{AtomicUsize, Ordering},
    },
    time::Duration,
};
use tokio::sync::{Notify, oneshot};
const LIMIT: Duration = Duration::from_secs(4);

async fn owner(runtime: &Runtime) -> (cordis_rs::FiberHandle, LiveLoader) {
    let (send, receive) = oneshot::channel();
    let send = Mutex::new(Some(send));
    let parent = runtime
        .context()
        .spawn(
            PreparedPlugin::prepare(
                FunctionPlugin::new("tree-owner", move |scope: PluginRunContext, _: Arc<()>| {
                    send.lock().unwrap().take().unwrap().send(scope).ok();
                    async { Ok::<_, Infallible>(()) }
                }),
                (),
            )
            .unwrap(),
        )
        .await
        .unwrap();
    let scope = receive.await.unwrap();
    (parent, LiveLoader::owned(&scope).unwrap())
}
fn clean(outcome: &LiveGroupOutcome) {
    for result in &outcome.entries {
        assert!(result.error.is_none(), "{:?}", result.error);
        assert!(
            result
                .cleanup
                .as_ref()
                .is_none_or(|report| report.cleanup_failures.is_empty())
        );
    }
}
struct Probe {
    applied: Arc<Mutex<Vec<(u32, EventScope)>>>,
    cleaned: Arc<AtomicUsize>,
}
impl Plugin for Probe {
    type Config = u32;
    type Input = u32;
    type PrepareError = Infallible;
    type ApplyError = Infallible;
    fn name(&self) -> &str {
        "tree-probe"
    }
    fn prepare(&self, value: u32) -> Result<u32, Infallible> {
        Ok(value)
    }
    fn inject(&self, _: &u32) -> InjectSpec {
        InjectSpec::none()
    }
    async fn apply(&self, scope: PluginRunContext, value: &u32) -> Result<(), Infallible> {
        self.applied
            .lock()
            .unwrap()
            .push((*value, scope.context().event_scope().clone()));
        let count = self.cleaned.clone();
        scope
            .defer_sync("probe", move || {
                count.fetch_add(1, Ordering::SeqCst);
                Ok::<_, Infallible>(())
            })
            .unwrap();
        Ok(())
    }
}
fn probe(
    applied: &Arc<Mutex<Vec<(u32, EventScope)>>>,
    cleaned: &Arc<AtomicUsize>,
    value: u32,
) -> PreparedPlugin<Probe> {
    PreparedPlugin::prepare(
        Probe {
            applied: applied.clone(),
            cleaned: cleaned.clone(),
        },
        value,
    )
    .unwrap()
}

#[tokio::test]
async fn nested_disable_preserves_each_entry_configuration_and_definition_identity() {
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let (parent, loader) = owner(&runtime).await;
    loader
        .insert_group(
            LiveLocation::root(),
            "outer",
            LiveGroupSpec::new().disabled(true),
        )
        .await
        .unwrap();
    loader
        .insert_group(
            LiveLocation::in_group("outer"),
            "inner",
            LiveGroupSpec::new(),
        )
        .await
        .unwrap();
    let applied = Arc::new(Mutex::new(Vec::new()));
    let cleaned = Arc::new(AtomicUsize::new(0));
    let entry = loader
        .insert_at(
            LiveLocation::in_group("inner"),
            "tool",
            probe(&applied, &cleaned, 1),
            true,
        )
        .await
        .unwrap();
    assert!(entry.enabled && entry.blocked_by_group && entry.fiber.is_none());
    let update = loader
        .prepare_update::<Probe>("tool", entry.revision, 3)
        .unwrap();
    loader.update_prepared(update).await.unwrap();
    let outcome = loader
        .set_group_enabled("outer", loader.get_group("outer").unwrap().revision, true)
        .await
        .unwrap();
    clean(&outcome);
    let first = loader.get("tool").unwrap().fiber.unwrap();
    assert_eq!(first.state, FiberState::Active);
    let identity = runtime
        .context()
        .registry()
        .get(first.fiber_id)
        .unwrap()
        .plugin_identity();
    let outcome = loader
        .set_group_enabled("outer", outcome.group.revision, false)
        .await
        .unwrap();
    clean(&outcome);
    let disabled = loader.get("tool").unwrap();
    assert!(disabled.enabled && disabled.blocked_by_group && disabled.fiber.is_none());
    assert!(loader.get_group("inner").unwrap().enabled);
    assert!(!loader.get_group("inner").unwrap().effective_enabled);
    let outcome = loader
        .set_group_enabled("outer", outcome.group.revision, true)
        .await
        .unwrap();
    clean(&outcome);
    let second = loader.get("tool").unwrap().fiber.unwrap();
    assert_ne!(second.fiber_id, first.fiber_id);
    assert_eq!(
        runtime
            .context()
            .registry()
            .get(second.fiber_id)
            .unwrap()
            .plugin_identity(),
        identity
    );
    assert_eq!(
        applied
            .lock()
            .unwrap()
            .iter()
            .map(|(value, _)| *value)
            .collect::<Vec<_>>(),
        vec![3, 3]
    );
    parent.dispose().await.unwrap();
    assert_eq!(cleaned.load(Ordering::SeqCst), 2);
    assert!(
        loader.groups().is_empty()
            && loader.entries().is_empty()
            && loader.root_children().is_empty()
    );
}

#[tokio::test]
async fn moving_across_groups_rebinds_scope_while_reordering_preserves_native_fibers() {
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let (parent, loader) = owner(&runtime).await;
    for key in ["a", "b"] {
        loader
            .insert_group(LiveLocation::root(), key, LiveGroupSpec::new().scoped())
            .await
            .unwrap();
    }
    let applied = Arc::new(Mutex::new(Vec::new()));
    let cleaned = Arc::new(AtomicUsize::new(0));
    let first = loader
        .insert_at(
            LiveLocation::in_group("a"),
            "x",
            probe(&applied, &cleaned, 1),
            true,
        )
        .await
        .unwrap();
    loader
        .insert_at(
            LiveLocation::in_group("a"),
            "y",
            probe(&applied, &cleaned, 2),
            true,
        )
        .await
        .unwrap();
    let reordered = loader
        .move_entry("x", first.revision, LiveLocation::in_group("a").at(1))
        .await
        .unwrap();
    assert!(reordered.error.is_none());
    assert_eq!(
        reordered.entry.fiber.as_ref().unwrap().fiber_id,
        first.fiber.as_ref().unwrap().fiber_id
    );
    assert_eq!(
        loader.get_group("a").unwrap().children,
        vec![LiveNode::Entry("y".into()), LiveNode::Entry("x".into())]
    );
    assert_eq!(applied.lock().unwrap().len(), 2);
    let moved = loader
        .move_entry("x", reordered.entry.revision, LiveLocation::in_group("b"))
        .await
        .unwrap();
    assert!(moved.error.is_none());
    assert_ne!(
        moved.entry.fiber.as_ref().unwrap().fiber_id,
        first.fiber.as_ref().unwrap().fiber_id
    );
    assert_eq!(moved.entry.parent.as_deref(), Some("b"));
    {
        let samples = applied.lock().unwrap();
        assert_ne!(samples[0].1, samples[2].1);
    }
    let before = loader.get("x").unwrap().fiber.unwrap().fiber_id;
    let outcome = loader
        .move_group(
            "b",
            loader.get_group("b").unwrap().revision,
            LiveLocation::root().at(0),
        )
        .await
        .unwrap();
    clean(&outcome);
    assert_eq!(loader.get("x").unwrap().fiber.unwrap().fiber_id, before);
    assert_eq!(
        loader.root_children(),
        vec![LiveNode::Group("b".into()), LiveNode::Group("a".into())]
    );
    let old_y = loader.get("y").unwrap().fiber.unwrap().fiber_id;
    let outcome = loader
        .move_group(
            "a",
            loader.get_group("a").unwrap().revision,
            LiveLocation::in_group("b"),
        )
        .await
        .unwrap();
    clean(&outcome);
    assert_ne!(loader.get("y").unwrap().fiber.unwrap().fiber_id, old_y);
    assert_eq!(outcome.group.parent.as_deref(), Some("b"));
    parent.dispose().await.unwrap();
    assert_eq!(cleaned.load(Ordering::SeqCst), 4);
}

#[tokio::test]
async fn invalid_moves_and_stale_group_requests_leave_the_current_tree_unchanged() {
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let (parent, loader) = owner(&runtime).await;
    loader
        .insert_group(LiveLocation::root(), "a", LiveGroupSpec::new())
        .await
        .unwrap();
    loader
        .insert_group(LiveLocation::in_group("a"), "b", LiveGroupSpec::new())
        .await
        .unwrap();
    let before = loader.get_group("a").unwrap();
    assert!(matches!(
        loader
            .move_group("a", before.revision, LiveLocation::in_group("b"))
            .await,
        Err(LiveLoaderError::GroupCycle)
    ));
    assert_eq!(loader.get_group("a").unwrap().revision, before.revision);
    assert_eq!(loader.get_group("a").unwrap().children, before.children);
    assert!(matches!(
        loader
            .move_group("a", before.revision, LiveLocation::in_group("missing"))
            .await,
        Err(LiveLoaderError::MissingGroup(_))
    ));
    let removed = loader.remove_group("a", before.revision).await.unwrap();
    assert!(removed.removed);
    let recreated = loader
        .insert_group(LiveLocation::root(), "a", LiveGroupSpec::new())
        .await
        .unwrap();
    assert_ne!(recreated.revision, before.revision);
    assert!(matches!(
        loader.set_group_enabled("a", before.revision, false).await,
        Err(LiveLoaderError::Conflict { .. })
    ));
    assert!(loader.get_group("b").is_none());
    parent.dispose().await.unwrap();
}

struct Model(u32);
impl Service for Model {
    const NAME: &'static str = "live-tree.model";
}
#[tokio::test]
async fn moving_rebinds_service_dependencies_and_invalid_placement_is_rejected_before_commit() {
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let (parent, loader) = owner(&runtime).await;
    for key in ["a", "b"] {
        loader
            .insert_group(
                LiveLocation::root(),
                key,
                LiveGroupSpec::new().place(ServicePlacement::isolated::<Model>()),
            )
            .await
            .unwrap();
    }
    let provider = FunctionPlugin::new("model", |scope: PluginRunContext, _: Arc<()>| async move {
        scope.provide(Arc::new(Model(7))).unwrap();
        Ok::<_, Infallible>(())
    });
    loader
        .insert_at(
            LiveLocation::in_group("a"),
            "provider",
            PreparedPlugin::prepare(provider, ()).unwrap(),
            true,
        )
        .await
        .unwrap();
    let values = Arc::new(Mutex::new(Vec::new()));
    let output = values.clone();
    let consumer = FunctionPlugin::new("consumer", move |scope: PluginRunContext, _: Arc<()>| {
        let output = output.clone();
        async move {
            output
                .lock()
                .unwrap()
                .push(scope.service_snapshot::<Model>().unwrap().0);
            Ok::<_, Infallible>(())
        }
    })
    .inject(InjectSpec::none().require::<Model>());
    let entry = loader
        .insert_at(
            LiveLocation::in_group("b"),
            "consumer",
            PreparedPlugin::prepare(consumer, ()).unwrap(),
            true,
        )
        .await
        .unwrap();
    assert_eq!(entry.fiber.unwrap().state, FiberState::Pending);
    assert!(values.lock().unwrap().is_empty());
    assert!(runtime.context().lookup_service::<Model>().is_err());
    let moved = loader
        .move_entry("consumer", entry.revision, LiveLocation::in_group("a"))
        .await
        .unwrap();
    assert!(moved.error.is_none());
    assert_eq!(moved.entry.fiber.unwrap().state, FiberState::Active);
    assert_eq!(*values.lock().unwrap(), vec![7]);
    let group = loader.get_group("a").unwrap();
    let provider = loader.get("provider").unwrap().fiber.unwrap().fiber_id;
    let other = Runtime::new(tokio::runtime::Handle::current());
    let foreign = other.context().new_realm::<Model>();
    assert!(matches!(
        loader
            .configure_group(
                "a",
                group.revision,
                LiveGroupSpec::new().place(ServicePlacement::shared::<Model>(foreign))
            )
            .await,
        Err(LiveLoaderError::Placement(_))
    ));
    assert_eq!(loader.get_group("a").unwrap().revision, group.revision);
    assert_eq!(
        loader.get("provider").unwrap().fiber.unwrap().fiber_id,
        provider
    );
    assert!(matches!(
        loader
            .configure_group(
                "a",
                group.revision,
                LiveGroupSpec::new()
                    .place(ServicePlacement::isolated::<Model>())
                    .place(ServicePlacement::isolated::<Model>())
            )
            .await,
        Err(LiveLoaderError::DuplicatePlacement(_))
    ));
    let configured = loader
        .configure_group(
            "a",
            group.revision,
            LiveGroupSpec::new()
                .scoped()
                .place(ServicePlacement::isolated::<Model>()),
        )
        .await
        .unwrap();
    clean(&configured);
    assert_ne!(
        loader.get("provider").unwrap().fiber.unwrap().fiber_id,
        provider
    );
    assert_eq!(*values.lock().unwrap(), vec![7, 7]);
    parent.dispose().await.unwrap();
}

#[tokio::test]
async fn group_disable_notifies_all_members_before_waiting_for_a_service_provider() {
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let (parent, loader) = owner(&runtime).await;
    loader
        .insert_group(LiveLocation::root(), "g", LiveGroupSpec::new())
        .await
        .unwrap();
    let cleaned = Arc::new(AtomicUsize::new(0));
    let count = cleaned.clone();
    let provider = FunctionPlugin::new("provider", move |scope: PluginRunContext, _: Arc<()>| {
        let count = count.clone();
        async move {
            scope.provide(Arc::new(Model(9))).unwrap();
            scope
                .defer_sync("provider", move || {
                    count.fetch_add(1, Ordering::SeqCst);
                    Ok::<_, Infallible>(())
                })
                .unwrap();
            Ok::<_, Infallible>(())
        }
    });
    loader
        .insert_at(
            LiveLocation::in_group("g"),
            "provider",
            PreparedPlugin::prepare(provider, ()).unwrap(),
            true,
        )
        .await
        .unwrap();
    let held = Arc::new(Mutex::new(Some(
        runtime.context().lease::<Model>().unwrap(),
    )));
    let consumer = FunctionPlugin::new("consumer", move |scope: PluginRunContext, _: Arc<()>| {
        let held = held.clone();
        async move {
            scope
                .defer_sync("consumer", move || {
                    drop(held.lock().unwrap().take());
                    Ok::<_, Infallible>(())
                })
                .unwrap();
            Ok::<_, Infallible>(())
        }
    });
    loader
        .insert_at(
            LiveLocation::in_group("g"),
            "consumer",
            PreparedPlugin::prepare(consumer, ()).unwrap(),
            true,
        )
        .await
        .unwrap();
    let outcome = tokio::time::timeout(
        LIMIT,
        loader.set_group_enabled("g", loader.get_group("g").unwrap().revision, false),
    )
    .await
    .unwrap()
    .unwrap();
    clean(&outcome);
    assert_eq!(outcome.entries.len(), 2);
    assert_eq!(cleaned.load(Ordering::SeqCst), 1);
    parent.dispose().await.unwrap();
}

#[tokio::test]
async fn cancelled_enable_wait_does_not_undo_accepted_group_changes_or_lose_cleanup() {
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let (parent, loader) = owner(&runtime).await;
    loader
        .insert_group(
            LiveLocation::root(),
            "g",
            LiveGroupSpec::new().disabled(true),
        )
        .await
        .unwrap();
    let entered = Arc::new(Notify::new());
    let released = Arc::new(Notify::new());
    let cleaned = Arc::new(AtomicUsize::new(0));
    let (start, resume, count) = (entered.clone(), released.clone(), cleaned.clone());
    let plugin = FunctionPlugin::new("blocked", move |scope: PluginRunContext, _: Arc<()>| {
        let (start, resume, count) = (start.clone(), resume.clone(), count.clone());
        async move {
            scope
                .defer_sync("blocked", move || {
                    count.fetch_add(1, Ordering::SeqCst);
                    Ok::<_, Infallible>(())
                })
                .unwrap();
            start.notify_one();
            resume.notified().await;
            Ok::<_, Infallible>(())
        }
    });
    loader
        .insert_at(
            LiveLocation::in_group("g"),
            "x",
            PreparedPlugin::prepare(plugin, ()).unwrap(),
            true,
        )
        .await
        .unwrap();
    let revision = loader.get_group("g").unwrap().revision;
    let control = loader.clone();
    let task = tokio::spawn(async move { control.set_group_enabled("g", revision, true).await });
    tokio::time::timeout(LIMIT, entered.notified())
        .await
        .unwrap();
    task.abort();
    assert!(task.await.unwrap_err().is_cancelled());
    released.notify_one();
    tokio::time::timeout(LIMIT, async {
        while !loader.get("x").is_some_and(|entry| {
            entry
                .fiber
                .is_some_and(|fiber| fiber.state == FiberState::Active)
        }) {
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    assert!(loader.get_group("g").unwrap().enabled);
    parent.dispose().await.unwrap();
    assert_eq!(cleaned.load(Ordering::SeqCst), 1);
    assert!(runtime.context().registry().is_empty());
    assert!(loader.groups().is_empty());
}

#[tokio::test]
async fn removing_a_subtree_reports_cleanup_failures_without_skipping_siblings() {
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let (parent, loader) = owner(&runtime).await;
    loader
        .insert_group(LiveLocation::root(), "outer", LiveGroupSpec::new())
        .await
        .unwrap();
    loader
        .insert_group(
            LiveLocation::in_group("outer"),
            "inner",
            LiveGroupSpec::new(),
        )
        .await
        .unwrap();
    let cleaned = Arc::new(AtomicUsize::new(0));
    for (key, group, fail) in [("a", "outer", true), ("b", "inner", false)] {
        let count = cleaned.clone();
        let plugin = FunctionPlugin::new(key, move |scope: PluginRunContext, _: Arc<()>| {
            let count = count.clone();
            async move {
                scope
                    .defer_sync("resource", move || {
                        count.fetch_add(1, Ordering::SeqCst);
                        if fail {
                            Err(io::Error::other("cleanup failed"))
                        } else {
                            Ok(())
                        }
                    })
                    .unwrap();
                Ok::<_, Infallible>(())
            }
        });
        loader
            .insert_at(
                LiveLocation::in_group(group),
                key,
                PreparedPlugin::prepare(plugin, ()).unwrap(),
                true,
            )
            .await
            .unwrap();
    }
    let removed = loader
        .remove_group("outer", loader.get_group("outer").unwrap().revision)
        .await
        .unwrap();
    assert!(removed.removed);
    assert_eq!(removed.entries.len(), 2);
    assert!(removed.entries.iter().all(|entry| entry.error.is_none()));
    assert_eq!(
        removed
            .entries
            .iter()
            .map(|entry| entry.cleanup.as_ref().unwrap().cleanup_failures.len())
            .sum::<usize>(),
        1
    );
    assert_eq!(cleaned.load(Ordering::SeqCst), 2);
    assert!(
        loader.entries().is_empty()
            && loader.groups().is_empty()
            && loader.root_children().is_empty()
    );
    parent.dispose().await.unwrap();
    assert_eq!(cleaned.load(Ordering::SeqCst), 2);
}

#[tokio::test]
async fn entry_disable_is_retained_when_its_parent_group_is_enabled_again() {
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let (parent, loader) = owner(&runtime).await;
    loader
        .insert_group(LiveLocation::root(), "g", LiveGroupSpec::new())
        .await
        .unwrap();
    let applied = Arc::new(Mutex::new(Vec::new()));
    let cleaned = Arc::new(AtomicUsize::new(0));
    let outside = loader
        .insert("outside", probe(&applied, &cleaned, 9), true)
        .await
        .unwrap()
        .fiber
        .unwrap()
        .fiber_id;
    let entry = loader
        .insert_at(
            LiveLocation::in_group("g"),
            "x",
            probe(&applied, &cleaned, 1),
            true,
        )
        .await
        .unwrap();
    loader.disable("x", entry.revision).await.unwrap();
    let disabled = loader
        .set_group_enabled("g", loader.get_group("g").unwrap().revision, false)
        .await
        .unwrap();
    clean(&disabled);
    let enabled = loader
        .set_group_enabled("g", disabled.group.revision, true)
        .await
        .unwrap();
    clean(&enabled);
    let entry = loader.get("x").unwrap();
    assert!(!entry.enabled && !entry.blocked_by_group && entry.fiber.is_none());
    assert_eq!(
        loader.get("outside").unwrap().fiber.unwrap().fiber_id,
        outside
    );
    assert_eq!(applied.lock().unwrap().len(), 2);
    parent.dispose().await.unwrap();
    assert_eq!(cleaned.load(Ordering::SeqCst), 2);
}

#[tokio::test]
async fn parent_shutdown_cancels_a_group_activation_that_is_still_applying() {
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let (parent, loader) = owner(&runtime).await;
    loader
        .insert_group(
            LiveLocation::root(),
            "g",
            LiveGroupSpec::new().disabled(true),
        )
        .await
        .unwrap();
    let entered = Arc::new(Notify::new());
    let cleaned = Arc::new(AtomicUsize::new(0));
    let (start, count) = (entered.clone(), cleaned.clone());
    let plugin = FunctionPlugin::new("pending", move |scope: PluginRunContext, _: Arc<()>| {
        let (start, count) = (start.clone(), count.clone());
        async move {
            scope
                .defer_sync("pending", move || {
                    count.fetch_add(1, Ordering::SeqCst);
                    Ok::<_, Infallible>(())
                })
                .unwrap();
            start.notify_one();
            std::future::pending::<()>().await;
            Ok::<_, Infallible>(())
        }
    });
    loader
        .insert_at(
            LiveLocation::in_group("g"),
            "x",
            PreparedPlugin::prepare(plugin, ()).unwrap(),
            true,
        )
        .await
        .unwrap();
    let revision = loader.get_group("g").unwrap().revision;
    let control = loader.clone();
    let task = tokio::spawn(async move { control.set_group_enabled("g", revision, true).await });
    tokio::time::timeout(LIMIT, entered.notified())
        .await
        .unwrap();
    tokio::time::timeout(LIMIT, parent.dispose())
        .await
        .unwrap()
        .unwrap();
    tokio::time::timeout(LIMIT, task)
        .await
        .unwrap()
        .unwrap()
        .ok();
    assert_eq!(cleaned.load(Ordering::SeqCst), 1);
    assert!(loader.groups().is_empty() && loader.entries().is_empty());
    assert!(runtime.context().registry().is_empty());
}

#[derive(Clone, Copy)]
enum TreeAction {
    Move,
    Disable,
}
struct TreeSignal;
impl cordis_rs::Event for TreeSignal {
    const NAME: &'static str = "live-tree.signal";
    type Args = TreeAction;
    type Output = ();
}
async fn callback_fixture(
    runtime: &Runtime,
) -> (
    cordis_rs::FiberHandle,
    LiveLoader,
    Arc<Mutex<Vec<EventScope>>>,
) {
    let (parent, loader) = owner(runtime).await;
    for key in ["a", "b"] {
        loader
            .insert_group(LiveLocation::root(), key, LiveGroupSpec::new().scoped())
            .await
            .unwrap();
    }
    let scopes = Arc::new(Mutex::new(Vec::new()));
    let output = scopes.clone();
    let control = loader.clone();
    let plugin = FunctionPlugin::new("self-moving", move |scope: PluginRunContext, _: Arc<()>| {
        let (output, loader) = (output.clone(), control.clone());
        async move {
            output
                .lock()
                .unwrap()
                .push(scope.context().event_scope().clone());
            scope
                .on::<TreeSignal>(
                    cordis_rs::Listener::observer(move |_, action| {
                        let loader = loader.clone();
                        async move {
                            let error = match action {
                                TreeAction::Move => {
                                    loader
                                        .move_entry(
                                            "self",
                                            loader.get("self").unwrap().revision,
                                            LiveLocation::in_group("b"),
                                        )
                                        .await
                                        .unwrap()
                                        .error
                                }
                                TreeAction::Disable => {
                                    loader
                                        .set_group_enabled(
                                            "a",
                                            loader.get_group("a").unwrap().revision,
                                            false,
                                        )
                                        .await
                                        .unwrap()
                                        .entries
                                        .pop()
                                        .unwrap()
                                        .error
                                }
                            };
                            assert!(matches!(
                                error,
                                Some(LiveLoaderError::OutcomeUnknown(
                                    cordis_rs::LifecycleError::RecursiveWait
                                ))
                            ));
                            Ok(())
                        }
                    })
                    .options(cordis_rs::ListenerOptions::global()),
                )
                .unwrap();
            Ok::<_, Infallible>(())
        }
    });
    loader
        .insert_at(
            LiveLocation::in_group("a"),
            "self",
            PreparedPlugin::prepare(plugin, ()).unwrap(),
            true,
        )
        .await
        .unwrap();
    (parent, loader, scopes)
}

#[tokio::test]
async fn moving_from_ones_own_callback_reports_unknown_then_refresh_finishes_rebinding() {
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let (parent, loader, scopes) = callback_fixture(&runtime).await;
    let old = loader.get("self").unwrap();
    tokio::time::timeout(
        LIMIT,
        runtime
            .context()
            .notify_serial::<TreeSignal>(cordis_rs::EventRouting::GlobalOnly, TreeAction::Move),
    )
    .await
    .unwrap()
    .unwrap();
    let uncertain = loader.get("self").unwrap();
    assert!(uncertain.needs_refresh);
    assert_eq!(uncertain.parent.as_deref(), Some("b"));
    let refreshed = tokio::time::timeout(LIMIT, loader.refresh("self"))
        .await
        .unwrap()
        .unwrap();
    assert!(!refreshed.needs_refresh);
    assert_eq!(refreshed.fiber.as_ref().unwrap().state, FiberState::Active);
    assert_ne!(
        refreshed.fiber.unwrap().fiber_id,
        old.fiber.unwrap().fiber_id
    );
    {
        let scopes = scopes.lock().unwrap();
        assert_eq!(scopes.len(), 2);
        assert_ne!(scopes[0], scopes[1]);
    }
    parent.dispose().await.unwrap();
}

#[tokio::test]
async fn disabling_ones_own_group_can_be_confirmed_before_enabling_the_saved_entry_again() {
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let (parent, loader, scopes) = callback_fixture(&runtime).await;
    tokio::time::timeout(
        LIMIT,
        runtime
            .context()
            .notify_serial::<TreeSignal>(cordis_rs::EventRouting::GlobalOnly, TreeAction::Disable),
    )
    .await
    .unwrap()
    .unwrap();
    assert!(!loader.get_group("a").unwrap().effective_enabled);
    assert!(loader.get("self").unwrap().needs_refresh);
    let refreshed = tokio::time::timeout(LIMIT, loader.refresh("self"))
        .await
        .unwrap()
        .unwrap();
    assert!(!refreshed.needs_refresh);
    assert!(refreshed.enabled && refreshed.blocked_by_group);
    assert_eq!(refreshed.fiber.unwrap().state, FiberState::Disposed);
    let enabled = loader
        .set_group_enabled("a", loader.get_group("a").unwrap().revision, true)
        .await
        .unwrap();
    clean(&enabled);
    assert_eq!(
        loader.get("self").unwrap().fiber.unwrap().state,
        FiberState::Active
    );
    assert_eq!(scopes.lock().unwrap().len(), 2);
    parent.dispose().await.unwrap();
}

#[tokio::test]
async fn enable_confirms_an_interrupted_move_and_rebinds_the_saved_configuration() {
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let (parent, loader, scopes) = callback_fixture(&runtime).await;
    tokio::time::timeout(
        LIMIT,
        runtime
            .context()
            .notify_serial::<TreeSignal>(cordis_rs::EventRouting::GlobalOnly, TreeAction::Move),
    )
    .await
    .unwrap()
    .unwrap();
    let current = loader.get("self").unwrap();
    assert!(current.needs_refresh);
    let enabled = tokio::time::timeout(LIMIT, loader.enable("self", current.revision))
        .await
        .unwrap()
        .unwrap();
    assert!(!enabled.needs_refresh);
    assert_eq!(enabled.parent.as_deref(), Some("b"));
    assert_eq!(enabled.fiber.as_ref().unwrap().state, FiberState::Active);
    let confirmed = loader.refresh("self").await.unwrap();
    assert_eq!(
        confirmed.fiber.unwrap().fiber_id,
        enabled.fiber.unwrap().fiber_id
    );
    {
        let scopes = scopes.lock().unwrap();
        assert_eq!(scopes.len(), 2);
        assert_ne!(scopes[0], scopes[1]);
    }
    parent.dispose().await.unwrap();
}

#[tokio::test]
async fn disabling_an_interrupted_move_then_enabling_does_not_rebind_twice() {
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let (parent, loader, scopes) = callback_fixture(&runtime).await;
    tokio::time::timeout(
        LIMIT,
        runtime
            .context()
            .notify_serial::<TreeSignal>(cordis_rs::EventRouting::GlobalOnly, TreeAction::Move),
    )
    .await
    .unwrap()
    .unwrap();
    let disabled = tokio::time::timeout(
        LIMIT,
        loader.disable("self", loader.get("self").unwrap().revision),
    )
    .await
    .unwrap()
    .unwrap();
    assert!(!disabled.entry.enabled);
    assert!(disabled.entry.fiber.is_none());
    let enabled = loader
        .enable("self", disabled.entry.revision)
        .await
        .unwrap();
    let confirmed = loader.refresh("self").await.unwrap();
    assert_eq!(
        confirmed.fiber.unwrap().fiber_id,
        enabled.fiber.unwrap().fiber_id
    );
    assert_eq!(scopes.lock().unwrap().len(), 2);
    parent.dispose().await.unwrap();
}

#[tokio::test]
async fn reordering_a_failed_entry_and_its_group_does_not_retry_apply() {
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let (parent, loader) = owner(&runtime).await;
    loader
        .insert_group(LiveLocation::root(), "g", LiveGroupSpec::new())
        .await
        .unwrap();
    let attempts = Arc::new(AtomicUsize::new(0));
    let count = attempts.clone();
    let plugin = FunctionPlugin::new("failed", move |_: PluginRunContext, _: Arc<()>| {
        let count = count.clone();
        async move {
            count.fetch_add(1, Ordering::SeqCst);
            Err::<(), _>(io::Error::other("apply failed"))
        }
    });
    let before = loader
        .insert_at(
            LiveLocation::in_group("g"),
            "failed",
            PreparedPlugin::prepare(plugin, ()).unwrap(),
            true,
        )
        .await
        .unwrap();
    assert_eq!(before.fiber.as_ref().unwrap().state, FiberState::Failed);
    let reordered = loader
        .move_entry("failed", before.revision, LiveLocation::in_group("g").at(0))
        .await
        .unwrap();
    assert!(reordered.error.is_none());
    assert_eq!(
        reordered.entry.fiber.unwrap().fiber_id,
        before.fiber.as_ref().unwrap().fiber_id
    );
    let group = loader
        .move_group(
            "g",
            loader.get_group("g").unwrap().revision,
            LiveLocation::root().at(0),
        )
        .await
        .unwrap();
    assert!(group.entries[0].error.is_none());
    assert_eq!(
        group.entries[0].entry.fiber.as_ref().unwrap().fiber_id,
        before.fiber.unwrap().fiber_id
    );
    assert_eq!(attempts.load(Ordering::SeqCst), 1);
    parent.dispose().await.unwrap();
}

#[tokio::test]
async fn concurrent_group_changes_commit_once_and_clean_the_member_once() {
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let (parent, loader) = owner(&runtime).await;
    loader
        .insert_group(LiveLocation::root(), "g", LiveGroupSpec::new())
        .await
        .unwrap();
    let applied = Arc::new(Mutex::new(Vec::new()));
    let cleaned = Arc::new(AtomicUsize::new(0));
    loader
        .insert_at(
            LiveLocation::in_group("g"),
            "x",
            probe(&applied, &cleaned, 1),
            true,
        )
        .await
        .unwrap();
    let revision = loader.get_group("g").unwrap().revision;
    let (a, b) = tokio::join!(
        loader.set_group_enabled("g", revision, false),
        loader.set_group_enabled("g", revision, false)
    );
    assert_eq!(usize::from(a.is_ok()) + usize::from(b.is_ok()), 1);
    let rejected = if a.is_err() { a } else { b };
    assert!(matches!(rejected, Err(LiveLoaderError::Conflict { .. })));
    assert_eq!(cleaned.load(Ordering::SeqCst), 1);
    parent.dispose().await.unwrap();
    assert_eq!(cleaned.load(Ordering::SeqCst), 1);
}

struct GroupPing;
impl cordis_rs::Event for GroupPing {
    const NAME: &'static str = "live-tree.group-ping";
    type Args = ();
    type Output = ();
}
#[tokio::test]
async fn a_group_context_reads_its_services_and_routes_events_only_to_its_subtree() {
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let (parent, loader) = owner(&runtime).await;
    for key in ["a", "b"] {
        loader
            .insert_group(
                LiveLocation::root(),
                key,
                LiveGroupSpec::new()
                    .scoped()
                    .place(ServicePlacement::isolated::<Model>()),
            )
            .await
            .unwrap();
    }
    let empty = loader.group_context("a").unwrap();
    assert!(loader.group_context("missing").is_none());
    let counts = [Arc::new(AtomicUsize::new(0)), Arc::new(AtomicUsize::new(0))];
    for (index, key) in ["a", "b"].into_iter().enumerate() {
        let count = counts[index].clone();
        let value = 7 + index as u32;
        let plugin = FunctionPlugin::new(
            "scoped-provider",
            move |scope: PluginRunContext, _: Arc<()>| {
                let count = count.clone();
                async move {
                    scope.provide(Arc::new(Model(value))).unwrap();
                    scope
                        .on::<GroupPing>(
                            cordis_rs::Listener::observer(move |_, ()| {
                                let count = count.clone();
                                async move {
                                    count.fetch_add(1, Ordering::SeqCst);
                                    Ok(())
                                }
                            })
                            .options(cordis_rs::ListenerOptions::scoped()),
                        )
                        .unwrap();
                    Ok::<_, Infallible>(())
                }
            },
        );
        loader
            .insert_at(
                LiveLocation::in_group(key),
                format!("provider-{key}"),
                PreparedPlugin::prepare(plugin, ()).unwrap(),
                true,
            )
            .await
            .unwrap();
    }
    assert_eq!(
        empty.event_scope(),
        loader.group_context("a").unwrap().event_scope()
    );
    assert_eq!(empty.lookup_service::<Model>().unwrap().0, 7);
    assert_eq!(
        loader
            .group_context("b")
            .unwrap()
            .lookup_service::<Model>()
            .unwrap()
            .0,
        8
    );
    assert!(runtime.context().lookup_service::<Model>().is_err());
    empty
        .notify_serial::<GroupPing>(
            cordis_rs::EventRouting::Subtree(empty.event_scope().clone()),
            (),
        )
        .await
        .unwrap();
    assert_eq!(counts[0].load(Ordering::SeqCst), 1);
    assert_eq!(counts[1].load(Ordering::SeqCst), 0);
    let disabled = loader
        .set_group_enabled("a", loader.get_group("a").unwrap().revision, false)
        .await
        .unwrap();
    clean(&disabled);
    empty
        .notify_serial::<GroupPing>(
            cordis_rs::EventRouting::Subtree(empty.event_scope().clone()),
            (),
        )
        .await
        .unwrap();
    assert_eq!(counts[0].load(Ordering::SeqCst), 1);
    assert!(empty.lookup_service::<Model>().is_err());
    parent.dispose().await.unwrap();
    assert!(loader.group_context("a").is_none());
}
