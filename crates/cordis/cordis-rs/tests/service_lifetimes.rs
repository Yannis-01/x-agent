use cordis_rs::{
    FiberState, PluginRunContext, PreparedPlugin, Runtime, Service, ServicePublication,
    sdk::FunctionPlugin,
};
use std::{
    convert::Infallible,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
};
struct Model(u32);
impl Service for Model {
    const NAME: &'static str = "lifetime.model";
}

async fn provider(
    runtime: &Runtime,
    value: u32,
    cleaned: Arc<AtomicBool>,
) -> cordis_rs::FiberHandle {
    runtime
        .context()
        .spawn(
            PreparedPlugin::prepare(
                FunctionPlugin::new("model", move |scope: PluginRunContext, _: Arc<()>| {
                    let cleaned = cleaned.clone();
                    async move {
                        scope.publish(Arc::new(Model(value))).unwrap();
                        scope
                            .defer("close model", move || async move {
                                cleaned.store(true, Ordering::SeqCst);
                                Ok::<_, Infallible>(())
                            })
                            .unwrap();
                        Ok::<_, Infallible>(())
                    }
                }),
                (),
            )
            .unwrap(),
        )
        .await
        .unwrap()
}

async fn unloading(fiber: &cordis_rs::FiberHandle) {
    let mut state = fiber.state();
    while state.state != FiberState::Unloading {
        state = fiber.wait_state(state.revision).await.unwrap();
    }
}

#[tokio::test]
async fn external_leases_pin_old_resources_and_withdrawal_rejects_new_readers() {
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let cleaned = Arc::new(AtomicBool::new(false));
    let old = provider(&runtime, 1, cleaned.clone()).await;
    let lease = runtime.context().lease::<Model>().unwrap();
    let clone = lease.clone();
    assert_eq!(lease.provider(), Some(old.id()));
    let stop = old.clone();
    let closing = tokio::spawn(async move { stop.dispose().await.unwrap() });
    unloading(&old).await;
    assert!(runtime.context().lease::<Model>().is_err());
    assert_eq!(lease.0, 1);
    assert!(!cleaned.load(Ordering::SeqCst));
    drop(lease);
    assert!(!closing.is_finished());
    drop(clone);
    assert!(closing.await.unwrap().cleanup_failures.is_empty());
    assert!(cleaned.load(Ordering::SeqCst));
}

#[tokio::test]
async fn an_inflight_bound_call_is_drained_without_idle_references_pinning_forever() {
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let cleaned = Arc::new(AtomicBool::new(false));
    let old = provider(&runtime, 7, cleaned.clone()).await;
    let reference = runtime.context().service_ref::<Model>().unwrap();
    let (entered, started) = tokio::sync::oneshot::channel();
    let (finish, resume) = tokio::sync::oneshot::channel();
    let call = reference.clone();
    let task = tokio::spawn(async move {
        call.call_async(move |lease, _| async move {
            entered.send(()).unwrap();
            resume.await.unwrap();
            lease.0
        })
        .await
        .unwrap()
    });
    started.await.unwrap();
    let stop = old.clone();
    let closing = tokio::spawn(async move { stop.dispose().await.unwrap() });
    unloading(&old).await;
    assert!(reference.call(|_, _| ()).is_err());
    assert!(!cleaned.load(Ordering::SeqCst));
    finish.send(()).unwrap();
    assert_eq!(task.await.unwrap(), 7);
    assert!(closing.await.unwrap().cleanup_failures.is_empty());
    assert!(cleaned.load(Ordering::SeqCst));
}

#[tokio::test]
async fn a_service_call_cannot_wait_for_its_own_provider_retirement() {
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let old = provider(&runtime, 3, Arc::new(AtomicBool::new(false))).await;
    let reference = runtime.context().service_ref::<Model>().unwrap();
    let stop = old.clone();
    let result = tokio::time::timeout(
        std::time::Duration::from_secs(2),
        reference.call_async(move |_, _| async move { stop.dispose().await }),
    )
    .await
    .unwrap()
    .unwrap();
    assert!(matches!(
        result,
        Err(cordis_rs::LifecycleError::RecursiveWait)
    ));
    old.dispose().await.unwrap();
}

#[tokio::test]
async fn stale_publication_control_cannot_change_or_remove_a_successor() {
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let saved = Arc::new(Mutex::new(None::<ServicePublication<Model>>));
    let output = saved.clone();
    let old = runtime
        .context()
        .spawn(
            PreparedPlugin::prepare(
                FunctionPlugin::new("controlled", move |scope: PluginRunContext, _: Arc<()>| {
                    let output = output.clone();
                    async move {
                        *output.lock().unwrap() = Some(scope.publish(Arc::new(Model(1))).unwrap());
                        Ok::<_, Infallible>(())
                    }
                }),
                (),
            )
            .unwrap(),
        )
        .await
        .unwrap();
    let mut control = saved.lock().unwrap().take().unwrap();
    old.dispose().await.unwrap();
    let new = provider(&runtime, 42, Arc::new(AtomicBool::new(false))).await;
    assert!(control.set(Some(Arc::new(Model(99)))).is_err());
    assert!(control.refresh().is_err());
    control.remove().await.unwrap();
    assert_eq!(runtime.context().lookup_service::<Model>().unwrap().0, 42);
    new.dispose().await.unwrap();
}
