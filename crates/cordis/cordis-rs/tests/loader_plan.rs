use cordis_rs::{
    InjectSpec, Plugin, PluginRunContext, PreparedPlugin, Runtime, Service, loader::EntrySpec,
    loader::LoadOutcome, loader::LoadPlanBuilder, loader::PlanError, loader::PreparedLoad,
    loader::ServicePlacement,
};
use std::{convert::Infallible, io, sync::Arc, time::Duration};
use tokio::{
    runtime::Handle,
    sync::{Notify, mpsc},
    time::timeout,
};

struct Required;

impl Service for Required {
    const NAME: &'static str = "loader-test.required";
}

struct FixturePlugin {
    required: bool,
    panic_on_drop: bool,
}

impl Drop for FixturePlugin {
    fn drop(&mut self) {
        assert!(!self.panic_on_drop, "故意让依赖不匹配的候选插件析构失败");
    }
}

impl Plugin for FixturePlugin {
    type Config = ();
    type Input = ();
    type PrepareError = Infallible;
    type ApplyError = Infallible;

    fn name(&self) -> &str {
        "loader-test.plugin"
    }

    fn prepare(&self, _: ()) -> Result<(), Self::PrepareError> {
        Ok(())
    }

    fn inject(&self, _: &()) -> InjectSpec {
        let spec = InjectSpec::none();
        if self.required {
            spec.require::<Required>()
        } else {
            spec
        }
    }

    async fn apply(&self, _: PluginRunContext, _: &()) -> Result<(), Self::ApplyError> {
        Ok(())
    }
}

fn prepared(required: bool) -> PreparedLoad {
    PreparedLoad::new(
        PreparedPlugin::prepare(
            FixturePlugin {
                required,
                panic_on_drop: false,
            },
            (),
        )
        .unwrap(),
    )
}

#[test]
fn rejects_a_foreign_group_and_duplicate_service_placement() {
    let mut builder = LoadPlanBuilder::new();
    let foreign = LoadPlanBuilder::<()>::new().root();

    assert!(matches!(
        builder.add_group(foreign),
        Err(PlanError::ForeignGroup)
    ));
    let duplicated = EntrySpec::new("duplicate", ())
        .place(ServicePlacement::isolated::<Required>())
        .place(ServicePlacement::isolated::<Required>());

    assert!(matches!(
        builder.add_entry(builder.root(), duplicated),
        Err(PlanError::DuplicatePlacement(Required::NAME))
    ));
}

#[tokio::test]
async fn loads_entries_in_tree_order_and_reports_failures_without_rolling_back_other_entries() {
    let runtime = Runtime::new(Handle::current());
    let context = runtime.context();
    let mut builder = LoadPlanBuilder::new();
    let root = builder.root();
    let first = builder
        .add_entry(root, EntrySpec::new("first", ()))
        .unwrap();
    let group = builder.add_group(root).unwrap();
    let last = builder.add_entry(root, EntrySpec::new("last", ())).unwrap();
    let failing = builder
        .add_entry(group, EntrySpec::new("failing", ()))
        .unwrap();
    let disabled = builder
        .add_entry(group, EntrySpec::new("disabled", ()).disabled(true))
        .unwrap();
    let plan = builder.build();

    let mut attempted = Vec::new();
    let report = plan
        .execute(&context, Handle::current(), |entry| {
            attempted.push(entry.id());
            if entry.plugin_key() == "failing" {
                Err(io::Error::other("测试 Resolver 失败").into())
            } else {
                Ok(prepared(false))
            }
        })
        .await;

    assert_eq!(attempted, [first, failing, last]);
    assert_eq!(
        report.iter().map(|entry| entry.id).collect::<Vec<_>>(),
        [first, failing, disabled, last]
    );
    assert!(matches!(&report[0].outcome, LoadOutcome::Mounted(_)));
    assert!(matches!(&report[1].outcome, LoadOutcome::Failed(_)));
    assert!(matches!(&report[2].outcome, LoadOutcome::Disabled));
    assert!(matches!(&report[3].outcome, LoadOutcome::Mounted(_)));
    for entry in report.into_iter().rev() {
        if let LoadOutcome::Mounted(handle) = entry.outcome {
            handle.dispose().await.unwrap();
        }
    }
}

#[tokio::test]
async fn applies_only_declared_explicit_placements_and_validates_required_dependencies() {
    let runtime = Runtime::new(Handle::current());
    let foreign_runtime = Runtime::new(Handle::current());
    let context = runtime.context();
    let foreign = foreign_runtime.context().new_realm::<Required>();
    let mut builder = LoadPlanBuilder::new();
    let root = builder.root();
    builder
        .add_entry(
            root,
            EntrySpec::new("bad-placement", ())
                .place(ServicePlacement::shared::<Required>(foreign)),
        )
        .unwrap();
    builder
        .add_entry(
            root,
            EntrySpec::new("bad-dependencies", ()).dependencies(InjectSpec::none()),
        )
        .unwrap();
    builder
        .add_entry(
            root,
            EntrySpec::new("ready-to-wait", ())
                .dependencies(InjectSpec::none().require::<Required>())
                .place(ServicePlacement::isolated::<Required>()),
        )
        .unwrap();

    let mut resolver_calls = 0;
    let report = builder
        .build()
        .execute(&context, Handle::current(), |_| {
            resolver_calls += 1;
            Ok(prepared(true))
        })
        .await;

    assert_eq!(resolver_calls, 2);
    assert!(matches!(&report[0].outcome, LoadOutcome::Failed(_)));
    assert!(matches!(&report[1].outcome, LoadOutcome::Failed(_)));
    let LoadOutcome::Mounted(handle) = &report[2].outcome else {
        panic!("有效加载项未交付")
    };
    assert_eq!(handle.state().state, cordis_rs::FiberState::Pending);
    handle.dispose().await.unwrap();
}

#[tokio::test]
async fn a_rejected_candidate_with_a_panicking_destructor_does_not_abort_the_plan() {
    let runtime = Runtime::new(Handle::current());
    let mut builder = LoadPlanBuilder::new();
    builder
        .add_entry(
            builder.root(),
            EntrySpec::new("mismatch", ()).dependencies(InjectSpec::none()),
        )
        .unwrap();
    builder
        .add_entry(builder.root(), EntrySpec::new("valid", ()))
        .unwrap();

    let report = builder
        .build()
        .execute(&runtime.context(), Handle::current(), |entry| {
            if entry.plugin_key() == "mismatch" {
                Ok(PreparedLoad::new(
                    PreparedPlugin::prepare(
                        FixturePlugin {
                            required: true,
                            panic_on_drop: true,
                        },
                        (),
                    )
                    .unwrap(),
                ))
            } else {
                Ok(prepared(false))
            }
        })
        .await;

    assert!(matches!(
        &report[0].outcome,
        LoadOutcome::Failed(cordis_rs::loader::LoadError::DependencyMismatch)
    ));
    assert_eq!(runtime.snapshot().fibers.len(), 1);
    let LoadOutcome::Mounted(fiber) = &report[1].outcome else {
        panic!("后续加载项应正常交付");
    };
    fiber.dispose().await.unwrap();
}

struct RollbackFixture {
    name: &'static str,
    stopping: Arc<Notify>,
    disposed: mpsc::UnboundedSender<&'static str>,
}

impl Plugin for RollbackFixture {
    type Config = ();
    type Input = ();
    type PrepareError = Infallible;
    type ApplyError = Infallible;

    fn name(&self) -> &str {
        self.name
    }

    fn prepare(&self, _: ()) -> Result<(), Self::PrepareError> {
        Ok(())
    }

    fn inject(&self, _: &()) -> InjectSpec {
        InjectSpec::none()
    }

    async fn apply(&self, context: PluginRunContext, _: &()) -> Result<(), Self::ApplyError> {
        if self.name == "blocking" {
            self.stopping.notify_one();
            context.cancelled().await;
        } else {
            let name = self.name;
            let disposed = self.disposed.clone();
            context
                .defer("effect", move || async move {
                    let _ = disposed.send(name);
                    Ok::<(), Infallible>(())
                })
                .unwrap();
        }
        Ok(())
    }
}

#[tokio::test]
async fn cancellation_disposes_unhanded_entries_in_reverse_order() {
    let runtime = Runtime::new(Handle::current());
    let context = runtime.context();
    let mut builder = LoadPlanBuilder::new();
    for name in ["first", "second", "blocking"] {
        builder
            .add_entry(builder.root(), EntrySpec::new(name, name))
            .unwrap();
    }
    let plan = builder.build();
    let stopping = Arc::new(Notify::new());
    let (disposed, mut receiver) = mpsc::unbounded_channel();

    let task = tokio::spawn({
        let stopping = stopping.clone();
        async move {
            plan.execute(&context, Handle::current(), |entry| {
                let plugin = RollbackFixture {
                    name: entry.config(),
                    stopping: stopping.clone(),
                    disposed: disposed.clone(),
                };
                Ok(PreparedLoad::new(
                    PreparedPlugin::prepare(plugin, ()).unwrap(),
                ))
            })
            .await
        }
    });

    timeout(Duration::from_secs(5), stopping.notified())
        .await
        .unwrap();
    task.abort();
    let result = task.await;
    assert!(matches!(result, Err(error) if error.is_cancelled()));
    let disposed = timeout(Duration::from_secs(5), async {
        [
            receiver.recv().await.unwrap(),
            receiver.recv().await.unwrap(),
        ]
    })
    .await
    .unwrap();
    assert_eq!(disposed, ["second", "first"]);
}

#[derive(Debug)]
struct ResolverErrorOnDrop;

impl std::fmt::Display for ResolverErrorOnDrop {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("加载项解析测试失败")
    }
}

impl std::error::Error for ResolverErrorOnDrop {}

impl Drop for ResolverErrorOnDrop {
    fn drop(&mut self) {
        panic!("故意让解析错误在析构时 panic");
    }
}

async fn cancel_plan_with_failed_entry(
    entries: &[&'static str],
) -> mpsc::UnboundedReceiver<&'static str> {
    let runtime = Runtime::new(Handle::current());
    let context = runtime.context();
    let mut builder = LoadPlanBuilder::new();
    for &name in entries {
        builder
            .add_entry(builder.root(), EntrySpec::new(name, name))
            .unwrap();
    }
    let plan = builder.build();
    let entered = Arc::new(Notify::new());
    let (disposed, receiver) = mpsc::unbounded_channel();

    let loading = tokio::spawn({
        let entered = entered.clone();
        async move {
            plan.execute(&context, Handle::current(), |entry| {
                let name = *entry.config();
                if name == "failing" {
                    return Err(Box::new(ResolverErrorOnDrop));
                }
                let plugin = RollbackFixture {
                    name,
                    stopping: entered.clone(),
                    disposed: disposed.clone(),
                };
                Ok(PreparedLoad::new(
                    PreparedPlugin::prepare(plugin, ()).unwrap(),
                ))
            })
            .await
        }
    });
    timeout(Duration::from_secs(1), entered.notified())
        .await
        .unwrap();
    loading.abort();
    assert!(matches!(loading.await, Err(error) if error.is_cancelled()));
    receiver
}

#[tokio::test(start_paused = true)]
async fn rollback_continues_after_a_resolver_error_panics_on_drop() {
    let mut disposed =
        cancel_plan_with_failed_entry(&["first", "failing", "second", "blocking"]).await;
    let cleaned = timeout(Duration::from_secs(1), async {
        [disposed.recv().await, disposed.recv().await]
    })
    .await
    .unwrap();
    assert_eq!(cleaned, [Some("second"), Some("first")]);
}

#[tokio::test(start_paused = true)]
async fn abandoned_errors_are_isolated_even_before_any_handle_is_acquired() {
    // blocking 项尚未稳定，不存在已经交给 Loader 的挂载句柄。
    let mut disposed = cancel_plan_with_failed_entry(&["failing", "blocking"]).await;
    assert_eq!(
        timeout(Duration::from_secs(1), disposed.recv())
            .await
            .unwrap(),
        None
    );
}

#[tokio::test]
async fn a_resolver_panic_with_a_panicking_payload_drops_only_the_failing_entry() {
    use cordis_rs::loader::LoadError;

    struct PanicPayload;
    impl Drop for PanicPayload {
        fn drop(&mut self) {
            panic!("故意让 Resolver panic 载荷在析构时再次 panic");
        }
    }

    let runtime = Runtime::new(Handle::current());
    let mut builder = LoadPlanBuilder::new();
    let root = builder.root();
    builder
        .add_entry(root, EntrySpec::new("first", ()))
        .unwrap();
    builder
        .add_entry(root, EntrySpec::new("failing", ()))
        .unwrap();
    builder.add_entry(root, EntrySpec::new("last", ())).unwrap();
    let plan = builder.build();
    let outcomes = plan
        .execute(&runtime.context(), Handle::current(), |entry| {
            if entry.plugin_key() == "failing" {
                std::panic::panic_any(PanicPayload);
            }
            Ok(prepared(false))
        })
        .await;

    assert_eq!(outcomes.len(), 3);
    assert!(matches!(
        outcomes[1].outcome,
        LoadOutcome::Failed(LoadError::ResolverPanicked)
    ));
    assert_eq!(runtime.snapshot().fibers.len(), 2);
    for entry in outcomes {
        if let LoadOutcome::Mounted(handle) = entry.outcome {
            handle.dispose().await.unwrap();
        }
    }
}
