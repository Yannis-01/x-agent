use cordis_rs::{
    Context, FiberState, InjectSpec, PluginRunContext, PreparedPlugin, Runtime, Service,
    sdk::FunctionPlugin,
};
use std::{
    convert::Infallible,
    sync::{
        Arc, Mutex,
        atomic::{AtomicUsize, Ordering},
    },
};

struct Store;
impl Service for Store {
    const NAME: &'static str = "authority.store";
}

#[tokio::test]
async fn only_an_explicit_scope_registers_resources_and_old_scopes_expire() {
    use cordis_rs::compat::v4::Context as TsContext;
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let saved = Arc::new(Mutex::new(None::<PluginRunContext>));
    let sink = saved.clone();
    let parent = runtime
        .context()
        .spawn(
            PreparedPlugin::prepare(
                FunctionPlugin::new("parent", move |scope: PluginRunContext, _: Arc<()>| {
                    let sink = sink.clone();
                    async move {
                        *sink.lock().unwrap() = Some(scope);
                        Ok::<_, Infallible>(())
                    }
                }),
                (),
            )
            .unwrap(),
        )
        .await
        .unwrap();
    let old = saved.lock().unwrap().take().unwrap();
    let view: Context = old.context().clone();
    assert_eq!(view.fiber().unwrap().id(), parent.id());
    let cleanups = Arc::new(AtomicUsize::new(0));
    let count = cleanups.clone();
    old.defer("explicit owner", move || async move {
        count.fetch_add(1, Ordering::SeqCst);
        Ok::<_, Infallible>(())
    })
    .unwrap();
    let child = TsContext::in_scope(old.clone())
        .inject(
            "waiting",
            InjectSpec::none().require::<Store>(),
            |_| async { Ok::<_, Infallible>(()) },
        )
        .await
        .unwrap();
    assert_eq!(child.state().state, FiberState::Pending);
    // Passing a read view to an explicitly independent operation grants no
    // registration authority over the source generation.
    let independent = view
        .spawn(
            PreparedPlugin::prepare(
                FunctionPlugin::new("independent", |_: PluginRunContext, _: Arc<()>| async {
                    Ok::<_, Infallible>(())
                }),
                (),
            )
            .unwrap(),
        )
        .await
        .unwrap();
    parent.restart().await.unwrap();
    assert_eq!(cleanups.load(Ordering::SeqCst), 1);
    assert_eq!(child.state().state, FiberState::Disposed);
    assert_eq!(independent.state().state, FiberState::Active);
    assert!(
        old.defer("expired", || async { Ok::<_, Infallible>(()) })
            .is_err()
    );
    assert!(
        TsContext::in_scope(old)
            .inject("stale", InjectSpec::none(), |_| async {
                Ok::<_, Infallible>(())
            })
            .await
            .is_err()
    );
    parent.dispose().await.unwrap();
    independent.dispose().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn concurrent_stop_never_exposes_a_partially_constructed_generation() {
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    for _ in 0..100 {
        let root = runtime.context();
        let mount = tokio::spawn(async move {
            root.spawn(
                PreparedPlugin::prepare(
                    FunctionPlugin::new("racing", |_: PluginRunContext, _: Arc<()>| async {
                        Ok::<_, Infallible>(())
                    }),
                    (),
                )
                .unwrap(),
            )
            .await
        });
        loop {
            let fibers = runtime.context().registry().fibers();
            if let Some(fiber) = fibers.first() {
                let report = fiber.dispose().await.unwrap();
                assert!(report.cleanup_failures.is_empty());
                break;
            }
            if mount.is_finished() {
                break;
            }
            tokio::task::yield_now().await;
        }
        match mount.await.unwrap() {
            Ok(fiber) => {
                fiber.dispose().await.unwrap();
            }
            Err(cordis_rs::LifecycleError::Closing) => {}
            Err(error) => panic!("ordinary cancellation became {error:?}"),
        }
    }
}
