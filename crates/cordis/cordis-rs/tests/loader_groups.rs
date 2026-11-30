#![cfg(feature = "loader")]
use cordis_rs::{
    FiberState, InjectSpec, InterceptedService, PluginRunContext, PreparedPlugin, Runtime, Service,
    loader::{
        EntrySpec, GroupSpec, LoadError, LoadOutcome, LoadPlanBuilder, PlanError, PreparedLoad,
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
};

struct Model;
impl Service for Model {
    const NAME: &'static str = "loader-groups.model";
}
impl InterceptedService for Model {
    type Config = bool;
    type Intercept = bool;
    fn merge(config: &mut bool, value: &bool) {
        *config = *value;
    }
}
fn empty() -> PreparedLoad {
    PreparedLoad::new(
        PreparedPlugin::prepare(
            FunctionPlugin::new("empty", |_: PluginRunContext, _: Arc<()>| async {
                Ok::<_, Infallible>(())
            }),
            (),
        )
        .unwrap(),
    )
}
async fn dispose(outcomes: Vec<cordis_rs::loader::EntryOutcome>) {
    for entry in &outcomes {
        if let LoadOutcome::Mounted(handle) = &entry.outcome {
            handle.request_dispose();
        }
    }
    for entry in outcomes {
        if let LoadOutcome::Mounted(handle) = entry.outcome {
            handle.dispose().await.unwrap();
        }
    }
}

#[tokio::test]
async fn include_keeps_tree_order_and_remaps_ids_with_nested_configuration() {
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let mut imported = LoadPlanBuilder::new();
    let imported_root = imported.root();
    imported
        .set_group(
            imported_root,
            GroupSpec::new().map_config(|_, value: &u32| Ok::<_, Infallible>(value + 10)),
        )
        .unwrap();
    let nested = imported
        .add_group_with(
            imported_root,
            GroupSpec::new().map_config(|_, value: &u32| Ok::<_, Infallible>(value * 2)),
        )
        .unwrap();
    let nested_entry = imported
        .add_entry(nested, EntrySpec::new("nested", 1))
        .unwrap();
    let imported_last = imported
        .add_entry(imported_root, EntrySpec::new("imported-last", 2))
        .unwrap();
    let mut outer = LoadPlanBuilder::new();
    let first = outer
        .add_entry(outer.root(), EntrySpec::new("first", 3))
        .unwrap();
    let included = outer.include(outer.root(), imported).unwrap();
    let last = outer
        .add_entry(outer.root(), EntrySpec::new("last", 4))
        .unwrap();
    assert_ne!(included.root(), imported_root);
    assert_ne!(included.group(nested).unwrap(), nested);
    assert!(included.entry(first).is_none());
    assert!(matches!(
        outer.add_entry(nested, EntrySpec::new("foreign", 0)),
        Err(PlanError::ForeignGroup)
    ));
    let plan = outer.build();
    assert_eq!(
        plan.entries()
            .iter()
            .map(|entry| entry.id())
            .collect::<Vec<_>>(),
        [
            first,
            included.entry(nested_entry).unwrap(),
            included.entry(imported_last).unwrap(),
            last
        ]
    );
    let mut seen = Vec::new();
    let report = plan
        .execute(
            &runtime.context(),
            tokio::runtime::Handle::current(),
            |entry| {
                seen.push((entry.plugin_key().to_owned(), *entry.config()));
                Ok(empty())
            },
        )
        .await;
    assert_eq!(
        seen,
        [
            ("first".into(), 3),
            ("nested".into(), 22),
            ("imported-last".into(), 12),
            ("last".into(), 4)
        ]
    );
    assert_eq!(plan.entries()[1].config(), &1);
    dispose(report).await;
}

#[tokio::test]
async fn a_group_shares_its_realm_and_event_scope_while_a_nested_override_is_separate() {
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let root = runtime.context();
    let mut builder = LoadPlanBuilder::new();
    let group = builder
        .add_group_with(
            builder.root(),
            GroupSpec::new()
                .scoped()
                .place(ServicePlacement::isolated::<Model>()),
        )
        .unwrap();
    builder
        .add_entry(group, EntrySpec::new("provider", ()))
        .unwrap();
    builder
        .add_entry(group, EntrySpec::new("consumer", ()))
        .unwrap();
    let nested = builder
        .add_group_with(
            group,
            GroupSpec::new()
                .scoped()
                .place(ServicePlacement::isolated::<Model>()),
        )
        .unwrap();
    builder
        .add_entry(nested, EntrySpec::new("nested-consumer", ()))
        .unwrap();
    let plan = builder.build();
    let report = plan
        .execute(&root, tokio::runtime::Handle::current(), |entry| {
            let provider = entry.plugin_key() == "provider";
            let plugin = FunctionPlugin::new(
                "realm-fixture",
                move |scope: PluginRunContext, _: Arc<()>| async move {
                    if provider {
                        scope.provide(Arc::new(Model)).unwrap();
                    } else {
                        scope.service_snapshot::<Model>().unwrap();
                    }
                    Ok::<_, Infallible>(())
                },
            )
            .inject(if provider {
                InjectSpec::none()
            } else {
                InjectSpec::none().require::<Model>()
            });
            Ok(PreparedLoad::new(
                PreparedPlugin::prepare(plugin, ()).unwrap(),
            ))
        })
        .await;
    let handles: Vec<_> = report
        .iter()
        .map(|entry| match &entry.outcome {
            LoadOutcome::Mounted(handle) => handle,
            _ => panic!("expected mount"),
        })
        .collect();
    assert_eq!(handles[1].state().state, FiberState::Active);
    assert_eq!(handles[2].state().state, FiberState::Pending);
    assert_eq!(
        handles[0].parent_context().event_scope(),
        handles[1].parent_context().event_scope()
    );
    assert_ne!(
        handles[0].parent_context().event_scope(),
        handles[2].parent_context().event_scope()
    );
    assert_ne!(
        handles[0].parent_context().event_scope(),
        root.event_scope()
    );
    assert!(root.lookup_service::<Model>().is_err());
    dispose(report).await;
}

#[tokio::test]
async fn disabled_groups_and_entries_skip_configuration_and_resolver_callbacks() {
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let mut builder = LoadPlanBuilder::new();
    let calls = Arc::new(AtomicUsize::new(0));
    let counts = calls.clone();
    builder
        .set_group(
            builder.root(),
            GroupSpec::new().map_config(move |_, value: &u32| {
                counts.fetch_add(1, Ordering::Relaxed);
                Ok::<_, Infallible>(*value)
            }),
        )
        .unwrap();
    builder
        .add_entry(
            builder.root(),
            EntrySpec::new("entry-disabled", 0).disabled(true),
        )
        .unwrap();
    let disabled = builder
        .add_group_with(
            builder.root(),
            GroupSpec::new()
                .disabled(true)
                .map_config(|_, _: &u32| -> Result<u32, io::Error> { panic!("disabled mapper") }),
        )
        .unwrap();
    let nested = builder.add_group(disabled).unwrap();
    builder
        .add_entry(nested, EntrySpec::new("group-disabled", 0))
        .unwrap();
    builder
        .add_entry(builder.root(), EntrySpec::new("enabled", 9))
        .unwrap();
    let mut resolved = Vec::new();
    let report = builder
        .build()
        .execute(
            &runtime.context(),
            tokio::runtime::Handle::current(),
            |entry| {
                resolved.push(entry.plugin_key().to_owned());
                Ok(empty())
            },
        )
        .await;
    assert_eq!(resolved, ["enabled"]);
    assert_eq!(calls.load(Ordering::Relaxed), 1);
    assert!(matches!(report[0].outcome, LoadOutcome::Disabled));
    assert!(matches!(report[1].outcome, LoadOutcome::Disabled));
    dispose(report).await;
}

#[tokio::test]
async fn mapper_errors_and_panics_keep_the_group_identity_and_do_not_stop_other_entries() {
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let mut builder = LoadPlanBuilder::new();
    let group = builder.root();
    builder
        .set_group(
            group,
            GroupSpec::new().map_config(|_, value: &u32| match value {
                1 => Err(io::Error::other("fixture configuration error")),
                2 => panic!("fixture configuration panic"),
                _ => Ok(*value + 10),
            }),
        )
        .unwrap();
    for value in 1..=3 {
        builder
            .add_entry(group, EntrySpec::new("entry", value))
            .unwrap();
    }
    let mut resolved = Vec::new();
    let report = builder
        .build()
        .execute(
            &runtime.context(),
            tokio::runtime::Handle::current(),
            |entry| {
                resolved.push(*entry.config());
                Ok(empty())
            },
        )
        .await;
    assert!(
        matches!(&report[0].outcome, LoadOutcome::Failed(LoadError::GroupConfig { group: actual, .. }) if *actual==group)
    );
    assert!(
        matches!(&report[1].outcome, LoadOutcome::Failed(LoadError::GroupConfigPanicked { group: actual }) if *actual==group)
    );
    assert_eq!(resolved, [13]);
    dispose(report).await;
}

#[tokio::test]
async fn group_placement_failure_affects_only_its_subtree() {
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let foreign = Runtime::new(tokio::runtime::Handle::current())
        .context()
        .new_realm::<Model>();
    let mut builder = LoadPlanBuilder::new();
    let group = builder
        .add_group_with(
            builder.root(),
            GroupSpec::new().place(ServicePlacement::shared::<Model>(foreign)),
        )
        .unwrap();
    builder
        .add_entry(group, EntrySpec::new("invalid", ()))
        .unwrap();
    builder
        .add_entry(builder.root(), EntrySpec::new("valid", ()))
        .unwrap();
    let mut resolved = Vec::new();
    let report = builder
        .build()
        .execute(
            &runtime.context(),
            tokio::runtime::Handle::current(),
            |entry| {
                resolved.push(entry.plugin_key().to_owned());
                Ok(empty())
            },
        )
        .await;
    assert!(
        matches!(&report[0].outcome, LoadOutcome::Failed(LoadError::GroupPlacement{group: actual, ..}) if *actual==group)
    );
    assert_eq!(resolved, ["valid"]);
    dispose(report).await;
}

#[tokio::test]
async fn configuration_need_not_be_clone_and_each_execution_starts_from_the_original() {
    struct Config(u32);
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let mut builder = LoadPlanBuilder::new();
    builder
        .set_group(
            builder.root(),
            GroupSpec::new().map_config(|context, config: &Config| {
                assert!(context.fiber().is_none());
                Ok::<_, Infallible>(Config(config.0 + 1))
            }),
        )
        .unwrap();
    builder
        .add_entry(builder.root(), EntrySpec::new("config", Config(4)))
        .unwrap();
    let plan = builder.build();
    for _ in 0..2 {
        let report = plan
            .execute(
                &runtime.context(),
                tokio::runtime::Handle::current(),
                |entry| {
                    assert_eq!(entry.config().0, 5);
                    Ok(empty())
                },
            )
            .await;
        dispose(report).await;
    }
    assert_eq!(plan.entries()[0].config().0, 4);
}

#[test]
fn foreign_groups_and_duplicate_placements_are_rejected_before_mutating_the_builder() {
    let mut builder = LoadPlanBuilder::<()>::new();
    let other = LoadPlanBuilder::<()>::new();
    let foreign = other.root();
    assert!(matches!(
        builder.include(foreign, other),
        Err(PlanError::ForeignGroup)
    ));
    assert!(matches!(
        builder.set_group(
            builder.root(),
            GroupSpec::new()
                .place(ServicePlacement::isolated::<Model>())
                .place(ServicePlacement::isolated::<Model>())
        ),
        Err(PlanError::DuplicatePlacement(_))
    ));
    builder
        .add_entry(builder.root(), EntrySpec::new("remaining", ()))
        .unwrap();
    assert_eq!(builder.build().entries().len(), 1);
}

#[tokio::test]
async fn planned_dependency_checks_compare_service_declarations_and_preserve_resolved_configuration()
 {
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let root = runtime.context();
    let provider = root
        .spawn(
            PreparedPlugin::prepare(
                FunctionPlugin::new(
                    "provider",
                    |scope: PluginRunContext, _: Arc<()>| async move {
                        scope.provide(Arc::new(Model)).unwrap();
                        Ok::<_, Infallible>(())
                    },
                ),
                (),
            )
            .unwrap(),
        )
        .await
        .unwrap();
    let mut builder = LoadPlanBuilder::new();
    builder
        .add_entry(
            builder.root(),
            EntrySpec::new("consumer", ())
                .dependencies(InjectSpec::none().require_configured::<Model>(false)),
        )
        .unwrap();
    let seen = Arc::new(Mutex::new(None));
    let output = seen.clone();
    let report = builder
        .build()
        .execute(&root, tokio::runtime::Handle::current(), |_| {
            let output = output.clone();
            let plugin =
                FunctionPlugin::new("consumer", move |scope: PluginRunContext, _: Arc<()>| {
                    *output.lock().unwrap() =
                        Some(scope.resolve_intercept::<Model>(false, []).unwrap());
                    async { Ok::<_, Infallible>(()) }
                })
                .inject(InjectSpec::none().require_configured::<Model>(true));
            Ok(PreparedLoad::new(
                PreparedPlugin::prepare(plugin, ()).unwrap(),
            ))
        })
        .await;
    assert_eq!(*seen.lock().unwrap(), Some(true));
    dispose(report).await;
    provider.dispose().await.unwrap();
}
