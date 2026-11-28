use cordis_rs::{
    Event, EventRouting, InjectSpec, LifecycleError, Listener, ListenerOptions, PluginRunContext,
    PreparedPlugin, Runtime, sdk::FunctionPlugin,
};
use std::{
    convert::Infallible,
    sync::{Arc, Mutex},
    time::Duration,
};
use tokio::sync::{Notify, oneshot};
struct Start;
impl Event for Start {
    const NAME: &'static str = "detach.start";
    type Args = ();
    type Output = ();
}
struct Work;
impl Event for Work {
    const NAME: &'static str = "detach.work";
    type Args = ();
    type Output = ();
}

async fn scope(context: cordis_rs::Context) -> (cordis_rs::FiberHandle, PluginRunContext) {
    let saved = Arc::new(Mutex::new(None));
    let output = saved.clone();
    let owner = context
        .spawn(
            PreparedPlugin::prepare(
                FunctionPlugin::new("scope", move |scope: PluginRunContext, _: Arc<()>| {
                    *output.lock().unwrap() = Some(scope);
                    async { Ok::<_, Infallible>(()) }
                })
                .inject(InjectSpec::none()),
                (),
            )
            .unwrap(),
        )
        .await
        .unwrap();
    let scope = saved.lock().unwrap().take().unwrap();
    (owner, scope)
}

#[tokio::test]
async fn an_async_emit_continuation_does_not_keep_the_emitters_wait_chain() {
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let root = runtime.context();
    let (origin, origin_scope) = scope(root.clone()).await;
    let (worker, worker_scope) = scope(root.clone()).await;
    let release = Arc::new(Notify::new());
    let signal = release.clone();
    let (done, completed) = oneshot::channel();
    let done = Arc::new(Mutex::new(Some(done)));
    let wait_origin = origin.clone();
    let wait_self = worker.clone();
    worker_scope
        .listen::<Work>(
            ListenerOptions::global(),
            Listener::observer(move |_, ()| {
                let release = signal.clone();
                let origin = wait_origin.clone();
                let own = wait_self.clone();
                let done = done.clone();
                async move {
                    release.notified().await;
                    let origin_result = origin.settle().await;
                    let self_result = own.settle().await;
                    done.lock()
                        .unwrap()
                        .take()
                        .unwrap()
                        .send((origin_result, self_result))
                        .unwrap();
                    Ok(())
                }
            }),
        )
        .unwrap();
    let emitter = origin_scope.context().clone();
    origin_scope
        .listen::<Start>(
            ListenerOptions::global(),
            Listener::observer_sync(move |_, ()| {
                emitter
                    .emit_now::<Work>(EventRouting::Broadcast, ())
                    .unwrap();
                Ok(())
            }),
        )
        .unwrap();
    root.notify_serial::<Start>(EventRouting::Broadcast, ())
        .await
        .unwrap();
    release.notify_one();
    let (origin_result, self_result) = tokio::time::timeout(Duration::from_secs(2), completed)
        .await
        .unwrap()
        .unwrap();
    assert!(
        origin_result.is_ok(),
        "finished emitter must no longer be an awaited ancestor: {origin_result:?}"
    );
    assert!(matches!(self_result, Err(LifecycleError::RecursiveWait)));
    worker.dispose().await.unwrap();
    origin.dispose().await.unwrap();
}

#[tokio::test]
async fn a_detached_callback_can_join_the_emitting_task_even_during_its_first_poll() {
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let root = runtime.context();
    let (owner, target) = scope(root.clone()).await;
    let task = Arc::new(Mutex::new(None::<cordis_rs::TaskHandle<()>>));
    let saved = task.clone();
    let (done, completed) = oneshot::channel();
    let done = Arc::new(Mutex::new(Some(done)));
    target
        .listen::<Work>(
            ListenerOptions::global(),
            Listener::observer(move |_, ()| {
                let task = saved.lock().unwrap().clone().unwrap();
                let done = done.clone();
                async move {
                    let result = task.join().await;
                    done.lock().unwrap().take().unwrap().send(result).unwrap();
                    Ok(())
                }
            }),
        )
        .unwrap();
    let start = Arc::new(Notify::new());
    let gate = start.clone();
    let emitter = root.clone();
    let origin = target
        .spawn_task(async move {
            gate.notified().await;
            emitter
                .emit_now::<Work>(EventRouting::Broadcast, ())
                .unwrap();
        })
        .unwrap();
    *task.lock().unwrap() = Some(origin.clone());
    start.notify_one();
    assert!(
        tokio::time::timeout(Duration::from_secs(2), completed)
            .await
            .unwrap()
            .unwrap()
            .is_ok()
    );
    origin.join().await.unwrap();
    owner.dispose().await.unwrap();
}

#[tokio::test]
async fn detached_work_does_not_keep_a_finished_callback_in_the_registration_wait_chain() {
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let root = runtime.context();
    let (owner, target) = scope(root.clone()).await;
    let origin = Arc::new(Mutex::new(None::<cordis_rs::EffectHandle>));
    let saved = origin.clone();
    let release = Arc::new(Notify::new());
    let gate = release.clone();
    let (done, completed) = oneshot::channel();
    let done = Arc::new(Mutex::new(Some(done)));
    target
        .listen::<Work>(
            ListenerOptions::global(),
            Listener::observer(move |_, ()| {
                let target = saved.lock().unwrap().clone().unwrap();
                let gate = gate.clone();
                let done = done.clone();
                async move {
                    gate.notified().await;
                    let result = target.dispose().await;
                    done.lock().unwrap().take().unwrap().send(result).unwrap();
                    Ok(())
                }
            }),
        )
        .unwrap();
    let emitter = root.clone();
    *origin.lock().unwrap() = Some(
        target
            .listen::<Start>(
                ListenerOptions::global(),
                Listener::observer_sync(move |_, ()| {
                    emitter
                        .emit_now::<Work>(EventRouting::Broadcast, ())
                        .unwrap();
                    Ok(())
                }),
            )
            .unwrap(),
    );
    root.notify_serial::<Start>(EventRouting::Broadcast, ())
        .await
        .unwrap();
    release.notify_one();
    assert!(
        tokio::time::timeout(Duration::from_secs(2), completed)
            .await
            .unwrap()
            .unwrap()
            .is_ok()
    );
    assert!(origin.lock().unwrap().as_ref().unwrap().is_disposed());
    owner.dispose().await.unwrap();
}
