use cordis_rs::{
    Event, Listener, ListenerOptions, PluginRunContext, PreparedPlugin, Runtime, Service,
    sdk::{FunctionPlugin, ServiceSlot},
};
use std::{convert::Infallible, sync::Arc, time::Duration};
use tokio::sync::{Semaphore, mpsc, oneshot};

struct Backend(mpsc::Sender<oneshot::Sender<u32>>);
impl Service for Backend {
    const NAME: &'static str = "retirement.backend";
}

fn backend(
    version: u32,
    entered: Arc<Semaphore>,
    release: Arc<Semaphore>,
) -> PreparedPlugin<FunctionPlugin<()>> {
    PreparedPlugin::prepare(
        FunctionPlugin::new("backend", move |scope: PluginRunContext, _: Arc<()>| {
            let (entered, release) = (entered.clone(), release.clone());
            async move {
                let (send, mut receive) = mpsc::channel::<oneshot::Sender<u32>>(8);
                scope
                    .spawn_task(async move {
                        while let Some(reply) = receive.recv().await {
                            entered.add_permits(1);
                            release.acquire().await.unwrap().forget();
                            let _ = reply.send(version);
                        }
                    })
                    .unwrap();
                scope.provide(Arc::new(Backend(send))).unwrap();
                Ok::<_, Infallible>(())
            }
        }),
        (),
    )
    .unwrap()
}

#[tokio::test]
async fn hot_swap_keeps_the_old_managed_backend_running_until_its_call_finishes() {
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let slot = ServiceSlot::<Backend>::new(runtime.context());
    let entered = Arc::new(Semaphore::new(0));
    let release = Arc::new(Semaphore::new(0));
    slot.replace(0, backend(1, entered.clone(), release.clone()))
        .await
        .unwrap();
    let lease = slot.lease().unwrap();
    let (send, receive) = oneshot::channel();
    lease.0.send(send).await.unwrap();
    entered.acquire().await.unwrap().forget();
    slot.replace(1, backend(2, entered.clone(), release.clone()))
        .await
        .unwrap();
    assert_ne!(lease.provider(), slot.lease().unwrap().provider());
    release.add_permits(1);
    assert_eq!(
        tokio::time::timeout(Duration::from_secs(2), receive)
            .await
            .unwrap()
            .unwrap(),
        1
    );
    drop(lease);
    let current = slot.lease().unwrap();
    let (send, receive) = oneshot::channel();
    current.0.send(send).await.unwrap();
    entered.acquire().await.unwrap().forget();
    release.add_permits(1);
    assert_eq!(receive.await.unwrap(), 2);
    drop(current);
    assert!(
        tokio::time::timeout(Duration::from_secs(2), slot.close())
            .await
            .unwrap()
            .into_iter()
            .all(|report| report.unwrap().cleanup_failures.is_empty())
    );
    assert!(runtime.context().registry().is_empty());
}

struct Signal;
impl Event for Signal {
    const NAME: &'static str = "retirement.signal";
    type Args = ();
    type Output = ();
}

async fn callback_retirement(escalate: bool) {
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let entered = Arc::new(Semaphore::new(0));
    let release = Arc::new(Semaphore::new(0));
    let (start, resume) = (entered.clone(), release.clone());
    let (scope_send, scope_receive) = oneshot::channel();
    let send = Arc::new(std::sync::Mutex::new(Some(scope_send)));
    let handle = runtime
        .context()
        .spawn(
            PreparedPlugin::prepare(
                FunctionPlugin::new("listener", move |scope: PluginRunContext, _: Arc<()>| {
                    let (start, resume, send) = (start.clone(), resume.clone(), send.clone());
                    async move {
                        scope
                            .on(Listener::<Signal>::observer(move |ctx, ()| {
                                let (start, resume) = (start.clone(), resume.clone());
                                async move {
                                    start.add_permits(1);
                                    if escalate {
                                        ctx.cancelled().await;
                                    } else {
                                        resume.acquire().await.unwrap().forget();
                                        assert!(!ctx.is_cancelled());
                                    }
                                    Ok(())
                                }
                            })
                            .options(ListenerOptions::global()))
                            .unwrap();
                        send.lock()
                            .unwrap()
                            .take()
                            .unwrap()
                            .send(scope.cancellation())
                            .unwrap();
                        Ok::<_, Infallible>(())
                    }
                }),
                (),
            )
            .unwrap(),
        )
        .await
        .unwrap();
    let cancellation = scope_receive.await.unwrap();
    let context = runtime.context();
    let call = tokio::spawn(async move {
        context
            .notify_serial::<Signal>(cordis_rs::EventRouting::GlobalOnly, ())
            .await
    });
    entered.acquire().await.unwrap().forget();
    handle.request_retire();
    assert!(!cancellation.is_cancelled());
    // A retained selection cannot start another callback after admission closes.
    let rejected = tokio::time::timeout(
        Duration::from_secs(2),
        runtime
            .context()
            .notify_serial::<Signal>(cordis_rs::EventRouting::GlobalOnly, ()),
    )
    .await;
    if rejected.is_err() {
        release.add_permits(2);
    }
    rejected
        .expect("retirement admitted another callback")
        .unwrap();
    assert_eq!(entered.available_permits(), 0);
    if escalate {
        handle.request_dispose();
    } else {
        release.add_permits(1);
    }
    tokio::time::timeout(Duration::from_secs(2), call)
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    let report = tokio::time::timeout(Duration::from_secs(2), handle.retire())
        .await
        .unwrap()
        .unwrap();
    assert!(report.cleanup_failures.is_empty());
    assert!(cancellation.is_cancelled());
}

#[tokio::test]
async fn graceful_retirement_drains_existing_callbacks_without_cancelling_them() {
    callback_retirement(false).await;
}

#[tokio::test]
async fn immediate_disposal_can_escalate_an_in_progress_graceful_retirement() {
    callback_retirement(true).await;
}
