use std::convert::Infallible;
use std::sync::{
    Arc, OnceLock,
    atomic::{AtomicUsize, Ordering},
};

use cordis_rs::{
    Event, EventRouting, FiberState, InjectSpec, Listener, ListenerOptions, Plugin,
    PluginRunContext, PreparedPlugin, ResourceError, Runtime, Service, ServiceRealm,
};

struct Model(&'static str);

impl Service for Model {
    const NAME: &'static str = "test.model";
}

struct ModelPlugin;

impl Plugin for ModelPlugin {
    type Config = Arc<Model>;
    type Input = Arc<Model>;
    type PrepareError = Infallible;
    type ApplyError = std::io::Error;

    fn name(&self) -> &str {
        "test.model-plugin"
    }

    fn prepare(&self, config: Self::Config) -> Result<Self::Input, Self::PrepareError> {
        Ok(config)
    }

    fn inject(&self, _input: &Self::Input) -> InjectSpec {
        InjectSpec::none()
    }

    async fn apply(
        &self,
        context: PluginRunContext,
        model: &Self::Input,
    ) -> Result<(), Self::ApplyError> {
        context
            .publish(model.clone())
            .map_err(std::io::Error::other)?;
        Ok(())
    }
}

#[tokio::test]
async fn published_service_is_visible_until_its_fiber_is_disposed() {
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let context = runtime.context();
    let prepared = PreparedPlugin::prepare(ModelPlugin, Arc::new(Model("local"))).unwrap();
    let fiber = context.spawn(prepared).await.unwrap();

    assert_eq!(context.lookup_service::<Model>().unwrap().0, "local");
    assert_eq!(runtime.snapshot().fibers.len(), 1);

    fiber.dispose().await.unwrap();
    assert!(context.lookup_service::<Model>().is_err());
    assert!(runtime.snapshot().fibers.is_empty());
    assert_eq!(fiber.state().state, FiberState::Disposed);
}

#[tokio::test(start_paused = true)]
async fn dropping_the_last_external_handle_keeps_the_active_fiber_resident() {
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let context = runtime.context();
    let fiber = context
        .spawn(PreparedPlugin::prepare(ModelPlugin, Arc::new(Model("resident"))).unwrap())
        .await
        .unwrap();
    let admitted = fiber.state();
    drop(fiber);

    // 虚拟时钟在就绪任务交还执行权后推进，覆盖丢弃句柄可能排入的停止任务。
    tokio::time::sleep(std::time::Duration::from_millis(1)).await;
    let residents = runtime.snapshot().fibers;
    assert_eq!(residents.len(), 1);
    assert_eq!(residents[0].fiber_id, admitted.fiber_id);
    assert_eq!(residents[0].state, FiberState::Active);
    assert_eq!(residents[0].revision, admitted.revision);
    assert_eq!(context.lookup_service::<Model>().unwrap().0, "resident");
}

#[tokio::test]
async fn one_runtime_cannot_read_another_runtimes_service() {
    let left = Runtime::new(tokio::runtime::Handle::current());
    let right = Runtime::new(tokio::runtime::Handle::current());
    let prepared = PreparedPlugin::prepare(ModelPlugin, Arc::new(Model("left"))).unwrap();
    let fiber = left.context().spawn(prepared).await.unwrap();

    assert!(right.context().lookup_service::<Model>().is_err());
    assert!(left.context().lookup_service::<Model>().is_ok());

    fiber.dispose().await.unwrap();
}

#[tokio::test]
async fn separately_acquired_root_contexts_allocate_distinct_private_realms() {
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let first_root = runtime.context();
    let second_root = runtime.context();
    let first = first_root
        .with_realm::<Model>(first_root.new_realm::<Model>())
        .unwrap();
    let second = second_root
        .with_realm::<Model>(second_root.new_realm::<Model>())
        .unwrap();
    let fiber = first
        .spawn(PreparedPlugin::prepare(ModelPlugin, Arc::new(Model("private"))).unwrap())
        .await
        .unwrap();

    assert!(second.lookup_service::<Model>().is_err());
    assert_eq!(first.lookup_service::<Model>().unwrap().0, "private");
    fiber.dispose().await.unwrap();
}

struct Signal;

impl Event for Signal {
    const NAME: &'static str = "test.derived-context.signal";
    type Args = ();
    type Output = ();
}

struct DerivedResources {
    realm: ServiceRealm,
    view: Arc<OnceLock<PluginRunContext>>,
    notices: Arc<AtomicUsize>,
}

impl Plugin for DerivedResources {
    type Config = ();
    type Input = ();
    type PrepareError = Infallible;
    type ApplyError = std::io::Error;

    fn name(&self) -> &str {
        "test.derived-context"
    }

    fn prepare(&self, (): ()) -> Result<(), Infallible> {
        Ok(())
    }

    fn inject(&self, (): &()) -> InjectSpec {
        InjectSpec::none()
    }

    async fn apply(&self, context: PluginRunContext, (): &()) -> Result<(), Self::ApplyError> {
        let scope = context.with_child_event_scope().event_scope().clone();
        let view = context
            .with_event_scope(scope)
            .map_err(std::io::Error::other)?
            .with_realm::<Model>(self.realm)
            .map_err(std::io::Error::other)?
            .with_intercept::<Model>("derived");
        assert!(context.intercepts::<Model, &str>().is_empty());
        assert_eq!(*view.intercepts::<Model, &str>()[0], "derived");
        view.publish(Arc::new(Model("isolated")))
            .map_err(std::io::Error::other)?;
        view.listen(
            ListenerOptions::scoped(),
            Listener::<Signal>::observer({
                let notices = self.notices.clone();
                move |_, ()| {
                    notices.fetch_add(1, Ordering::SeqCst);
                    std::future::ready(Ok(()))
                }
            }),
        )
        .map_err(std::io::Error::other)?;
        assert!(self.view.set(view).is_ok());
        Ok(())
    }
}

#[tokio::test]
async fn derived_apply_context_keeps_resource_ownership_and_exact_isolation() {
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let root = runtime.context();
    let realm = root.new_realm::<Model>();
    let isolated_root = runtime.context().with_realm::<Model>(realm).unwrap();
    let view = Arc::new(OnceLock::new());
    let notices = Arc::new(AtomicUsize::new(0));
    let fiber = root
        .spawn(
            PreparedPlugin::prepare(
                DerivedResources {
                    realm,
                    view: view.clone(),
                    notices: notices.clone(),
                },
                (),
            )
            .unwrap(),
        )
        .await
        .unwrap();
    let view = view.get().unwrap();
    assert_eq!(runtime.snapshot().fibers.len(), 1);
    assert!(root.lookup_service::<Model>().is_err());
    assert_eq!(
        isolated_root.lookup_service::<Model>().unwrap().0,
        "isolated"
    );
    let private_route = EventRouting::TargetAndAncestors(view.event_scope().clone());
    root.notify_serial::<Signal>(
        EventRouting::TargetAndAncestors(root.event_scope().clone()),
        (),
    )
    .await
    .unwrap();
    assert_eq!(notices.load(Ordering::SeqCst), 0);
    root.notify_serial::<Signal>(private_route.clone(), ())
        .await
        .unwrap();
    assert_eq!(notices.load(Ordering::SeqCst), 1);

    fiber.dispose().await.unwrap();
    assert!(view.is_cancelled());
    assert!(isolated_root.lookup_service::<Model>().is_err());
    assert!(matches!(
        view.publish(Arc::new(Model("retired"))),
        Err(ResourceError::Closed(_))
    ));
    assert!(matches!(
        view.with_child_event_scope().listen(
            ListenerOptions::scoped(),
            Listener::<Signal>::observer(|_, ()| std::future::ready(Ok(())))
        ),
        Err(ResourceError::Closed(_))
    ));
    root.notify_serial::<Signal>(private_route, ())
        .await
        .unwrap();
    assert_eq!(notices.load(Ordering::SeqCst), 1);
}
