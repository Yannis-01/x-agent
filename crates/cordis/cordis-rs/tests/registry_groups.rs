use cordis_rs::{
    Context, FiberState, InjectSpec, Plugin, PluginRunContext, PreparedPlugin, Runtime, Service,
    sdk::FunctionPlugin,
};
use std::{
    collections::HashSet,
    convert::Infallible,
    io,
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
    time::Duration,
};

fn host() -> Context {
    Runtime::new(tokio::runtime::Handle::current()).context()
}
fn empty(name: &str) -> FunctionPlugin<()> {
    FunctionPlugin::new(name, |_: PluginRunContext, _: Arc<()>| async {
        Ok::<_, Infallible>(())
    })
}

#[tokio::test]
async fn clones_share_a_group_but_same_name_and_rust_type_do_not_merge_definitions() {
    let root = host();
    let first = empty("same-name");
    let first_id = first.identity();
    let second = empty("same-name");
    let second_id = second.identity();
    assert_ne!(first_id, second_id);
    let a = root
        .spawn(PreparedPlugin::prepare(first.clone(), ()).unwrap())
        .await
        .unwrap();
    let b = root
        .with_child_event_scope()
        .spawn(PreparedPlugin::prepare(second, ()).unwrap())
        .await
        .unwrap();
    let c = root
        .spawn(PreparedPlugin::prepare(first, ()).unwrap())
        .await
        .unwrap();
    let groups = root.registry().plugin_groups();
    assert_eq!(root.registry().len(), 3);
    assert_eq!(groups.len(), 2);
    assert_eq!(groups[0].identity, first_id);
    assert_eq!(
        groups[0]
            .fibers
            .iter()
            .map(|fiber| fiber.id())
            .collect::<Vec<_>>(),
        [a.id(), c.id()]
    );
    assert_eq!(groups[1].identity, second_id);
    assert_eq!(groups[1].fibers[0].id(), b.id());
    a.dispose().await.unwrap();
    let reordered = root.registry().plugin_groups();
    assert_eq!(
        reordered
            .iter()
            .map(|group| group.identity)
            .collect::<Vec<_>>(),
        [second_id, first_id]
    );
    // An earlier snapshot keeps its own member order and the stopped handle.
    assert_eq!(groups[0].fibers[0].id(), a.id());
    assert_eq!(groups[0].fibers[0].state().state, FiberState::Disposed);
    c.dispose().await.unwrap();
    let remaining = root.registry().plugin_groups();
    assert_eq!(remaining.len(), 1);
    assert_eq!(remaining[0].identity, second_id);
    b.dispose().await.unwrap();
    assert!(root.registry().plugin_groups().is_empty());
}

struct Missing;
impl Service for Missing {
    const NAME: &'static str = "groups.missing";
}
#[derive(Clone, Copy)]
enum Mode {
    Active,
    Pending,
    Failed,
}
struct Family;
impl Plugin for Family {
    type Config = Mode;
    type Input = Mode;
    type PrepareError = Infallible;
    type ApplyError = io::Error;
    fn name(&self) -> &str {
        "typed-family"
    }
    fn prepare(&self, mode: Mode) -> Result<Mode, Infallible> {
        Ok(mode)
    }
    fn inject(&self, mode: &Mode) -> InjectSpec {
        if matches!(mode, Mode::Pending) {
            InjectSpec::none().require::<Missing>()
        } else {
            InjectSpec::none()
        }
    }
    async fn apply(&self, _: PluginRunContext, mode: &Mode) -> Result<(), io::Error> {
        if matches!(mode, Mode::Failed) {
            Err(io::Error::other("expected startup failure"))
        } else {
            Ok(())
        }
    }
}

#[tokio::test]
async fn a_type_family_includes_pending_failed_and_active_instances() {
    let root = host();
    let mut fibers = Vec::new();
    for mode in [Mode::Pending, Mode::Failed, Mode::Active] {
        fibers.push(
            root.spawn(PreparedPlugin::prepare(Family, mode).unwrap())
                .await
                .unwrap(),
        );
    }
    let groups = root.registry().plugin_groups();
    assert_eq!(groups.len(), 1);
    assert_eq!(groups[0].identity, Family.identity());
    assert_eq!(
        groups[0]
            .fibers
            .iter()
            .map(|fiber| fiber.state().state)
            .collect::<Vec<_>>(),
        [FiberState::Pending, FiberState::Failed, FiberState::Active]
    );
    root.registry().remove_plugins::<Family>().await;
    assert!(root.registry().is_empty());
    // Definition identity is metadata; disposal does not erase it from a retained handle.
    assert!(
        fibers
            .iter()
            .all(|fiber| fiber.plugin_identity() == Family.identity())
    );
}

#[tokio::test]
async fn a_retained_group_does_not_delay_cleanup_or_update_its_membership() {
    let root = host();
    let cleaned = Arc::new(AtomicUsize::new(0));
    let plugin = FunctionPlugin::new("snapshot-resource", {
        let cleaned = cleaned.clone();
        move |scope: PluginRunContext, _: Arc<()>| {
            let cleaned = cleaned.clone();
            async move {
                scope
                    .defer_sync("resource", move || {
                        cleaned.fetch_add(1, Ordering::SeqCst);
                        Ok::<_, Infallible>(())
                    })
                    .unwrap();
                Ok::<_, Infallible>(())
            }
        }
    });
    let fiber = root
        .spawn(PreparedPlugin::prepare(plugin, ()).unwrap())
        .await
        .unwrap();
    let groups = root.registry().plugin_groups();
    fiber.dispose().await.unwrap();
    assert_eq!(cleaned.load(Ordering::SeqCst), 1);
    assert!(root.registry().plugin_groups().is_empty());
    assert_eq!(groups[0].fibers.len(), 1);
    assert_eq!(groups[0].fibers[0].state().state, FiberState::Disposed);
    assert_eq!(groups[0].fibers[0].plugin_identity(), groups[0].identity);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn grouping_during_batch_disposal_keeps_unique_members_and_does_not_block_cleanup() {
    let root = host();
    let plugin = empty("concurrent-groups");
    let identity = plugin.identity();
    for _ in 0..64 {
        root.spawn(PreparedPlugin::prepare(plugin.clone(), ()).unwrap())
            .await
            .unwrap();
    }
    let registry = root.registry();
    let deleting = registry.clone();
    let task = tokio::spawn(async move { deleting.delete_plugin(identity).await });
    tokio::time::timeout(Duration::from_secs(5), async {
        for _ in 0..100 {
            let mut ids = HashSet::new();
            let mut definitions = HashSet::new();
            for group in registry.plugin_groups() {
                assert!(definitions.insert(group.identity));
                for fiber in group.fibers {
                    assert_eq!(fiber.plugin_identity(), group.identity);
                    assert!(ids.insert(fiber.id()));
                }
            }
            tokio::task::yield_now().await;
        }
        let results = task.await.unwrap();
        assert_eq!(results.len(), 64);
        assert!(
            results
                .iter()
                .all(|result| result.as_ref().unwrap().cleanup_failures.is_empty())
        );
    })
    .await
    .unwrap();
    assert!(registry.plugin_groups().is_empty());
}
