use cordis_rs::{PluginRunContext, PreparedPlugin, Runtime, TaskError, sdk::FunctionPlugin};
use std::{
    convert::Infallible,
    sync::{Arc, Mutex},
};
use tokio::sync::oneshot;
async fn mount_scope() -> (cordis_rs::FiberHandle, PluginRunContext) {
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let captured = Arc::new(Mutex::new(None));
    let export = captured.clone();
    let plugin = FunctionPlugin::new("timers", move |ctx: PluginRunContext, _: Arc<()>| {
        *export.lock().unwrap() = Some(ctx);
        async { Ok::<_, Infallible>(()) }
    });
    let fiber = runtime
        .context()
        .spawn(PreparedPlugin::prepare(plugin, ()).unwrap())
        .await
        .unwrap();
    let context = captured.lock().unwrap().take().unwrap();
    (fiber, context)
}

#[tokio::test(start_paused = true)]
async fn tasks_return_results_isolate_panics_and_stop_on_generation_close() {
    let (fiber, ctx) = mount_scope().await;
    let task = ctx.spawn_task(async { 42_u32 }).unwrap();
    assert_eq!(*task.join().await.unwrap(), 42);
    let failed = ctx
        .spawn_task(async {
            panic!("task panic");
        })
        .unwrap();
    assert_eq!(failed.join().await.unwrap_err(), TaskError::Panicked);
    let (dropped, received) = oneshot::channel::<()>();
    let blocked = ctx
        .spawn_task(async move {
            struct OnDrop(Option<oneshot::Sender<()>>);
            impl Drop for OnDrop {
                fn drop(&mut self) {
                    let _ = self.0.take().unwrap().send(());
                }
            }
            let _guard = OnDrop(Some(dropped));
            std::future::pending::<()>().await;
        })
        .unwrap();
    tokio::task::yield_now().await;
    fiber.dispose().await.unwrap();
    received.await.unwrap();
    assert_eq!(blocked.join().await.unwrap_err(), TaskError::Cancelled);
    assert!(ctx.spawn_task(async {}).is_err());
}
