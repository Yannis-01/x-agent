use cordis_rs::{
    Event, EventRouting, FiberState, InjectSpec, LifecycleError, Listener, ListenerOptions, Plugin,
    PluginRunContext, PreparedPlugin, ResourceError, Runtime, Service,
};
use std::{convert::Infallible, sync::Arc, time::Duration};
struct Shared;
impl Service for Shared {
    const NAME: &'static str = "batch.shared";
}
#[derive(Clone, Copy)]
enum Role {
    Provider,
    Consumer,
}
struct Family;
impl Plugin for Family {
    type Config = Role;
    type Input = Role;
    type PrepareError = Infallible;
    type ApplyError = ResourceError;
    fn name(&self) -> &str {
        "batch.family"
    }
    fn prepare(&self, role: Role) -> Result<Role, Infallible> {
        Ok(role)
    }
    fn inject(&self, role: &Role) -> InjectSpec {
        match role {
            Role::Provider => InjectSpec::none(),
            Role::Consumer => InjectSpec::none().require::<Shared>(),
        }
    }
    async fn apply(&self, scope: PluginRunContext, role: &Role) -> Result<(), ResourceError> {
        match role {
            Role::Provider => {
                scope.publish(Arc::new(Shared))?;
            }
            Role::Consumer => {
                scope.service::<Shared>().unwrap();
            }
        }
        Ok(())
    }
}

async fn dependency_batch(by_type: bool) {
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let root = runtime.context();
    let provider = root
        .spawn(PreparedPlugin::prepare(Family, Role::Provider).unwrap())
        .await
        .unwrap();
    let consumer = root
        .spawn(PreparedPlugin::prepare(Family, Role::Consumer).unwrap())
        .await
        .unwrap();
    assert_eq!(consumer.state().state, FiberState::Active);
    tokio::time::timeout(Duration::from_secs(2), async {
        if by_type {
            let reports = root.registry().remove_plugins::<Family>().await;
            assert_eq!(reports.len(), 2);
            assert!(
                reports
                    .iter()
                    .all(|r| r.outcome.as_ref().unwrap().cleanup_failures.is_empty())
            );
        } else {
            let reports = root.registry().delete_plugin(Family.identity()).await;
            assert_eq!(reports.len(), 2);
            assert!(
                reports
                    .into_iter()
                    .all(|r| r.unwrap().cleanup_failures.is_empty())
            );
        }
    })
    .await
    .unwrap();
    assert_eq!(provider.state().state, FiberState::Disposed);
    assert!(root.registry().is_empty());
}
#[tokio::test]
async fn typed_removal_stops_dependents_before_awaiting_a_provider() {
    dependency_batch(true).await;
}
#[tokio::test]
async fn identity_removal_stops_dependents_before_awaiting_a_provider() {
    dependency_batch(false).await;
}

struct Request;
impl Event for Request {
    const NAME: &'static str = "batch.request";
    type Args = ();
    type Output = ();
}
struct Recursive;
impl Plugin for Recursive {
    type Config = ();
    type Input = ();
    type PrepareError = Infallible;
    type ApplyError = ResourceError;
    fn name(&self) -> &str {
        "batch.recursive"
    }
    fn prepare(&self, _: ()) -> Result<(), Infallible> {
        Ok(())
    }
    fn inject(&self, _: &()) -> InjectSpec {
        InjectSpec::none()
    }
    async fn apply(&self, scope: PluginRunContext, _: &()) -> Result<(), ResourceError> {
        let registry = scope.registry();
        scope.listen(
            ListenerOptions::global(),
            Listener::<Request>::observer(move |_, ()| {
                let registry = registry.clone();
                async move {
                    let outcomes = registry.remove_plugins::<Recursive>().await;
                    assert_eq!(outcomes.len(), 2);
                    assert!(
                        outcomes
                            .iter()
                            .all(|r| matches!(r.outcome, Err(LifecycleError::RecursiveWait)))
                    );
                    Ok(())
                }
            }),
        )?;
        Ok(())
    }
}
#[tokio::test]
async fn a_recursive_batch_is_rejected_before_any_selected_fiber_is_stopped() {
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let root = runtime.context();
    for _ in 0..2 {
        root.spawn(PreparedPlugin::prepare(Recursive, ()).unwrap())
            .await
            .unwrap();
    }
    root.notify_serial::<Request>(EventRouting::GlobalOnly, ())
        .await
        .unwrap();
    assert!(
        root.registry()
            .fibers()
            .iter()
            .all(|f| f.state().state == FiberState::Active)
    );
    root.registry().remove_plugins::<Recursive>().await;
}
