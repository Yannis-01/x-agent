use cordis_plugin_sdk::sdk::PropertyContextExt as _;
use std::{sync::Arc, time::Duration};
use tokio::sync::watch;

// 验证插件代次负责关闭调度输入并收束在途任务。

use background_jobs_contracts::services::{DrainError, SchedulerFuture};
type SchedulerService = background_jobs_contracts::services::SchedulerService<()>;
type SchedulerPlugin = codeagent_plugin_background_jobs::scheduler::SchedulerPlugin<()>;
use cordis_plugin_sdk::{PreparedPlugin, Runtime};
use tokio::sync::oneshot;

#[tokio::test]
async fn retiring_scheduler_delivers_stop_and_waits_for_the_persisted_tail() {
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let ctx = runtime.context();
    let (launched, started) = oneshot::channel();
    let (acknowledge, stopped) = oneshot::channel();
    let (complete, tail) = oneshot::channel();
    let launcher = Box::new(move |_, mut stop: watch::Receiver<bool>| {
        Box::pin(async move {
            launched.send(()).unwrap();
            stop.wait_for(|stopped| *stopped).await.unwrap();
            acknowledge.send(()).unwrap();
            tail.await.unwrap();
            Ok(())
        }) as SchedulerFuture
    });
    let fiber = ctx
        .spawn(
            PreparedPlugin::prepare(SchedulerPlugin::new(), (launcher, Duration::from_secs(5)))
                .unwrap(),
        )
        .await
        .unwrap();
    // Keep the old scheduler to verify its own start() gate while its tail is draining.
    let service = ctx
        .reflect()
        .get::<SchedulerService>(cordis_plugin_sdk::ServiceVisibility::Published)
        .unwrap()
        .unwrap();
    let (_parent, signal) = watch::channel(false);
    let lock = Arc::new(tempfile::tempfile().unwrap());
    service.start((), signal.clone(), lock.clone()).unwrap();
    started.await.unwrap();

    let disposal = tokio::spawn(async move { fiber.dispose().await.unwrap() });
    stopped.await.unwrap();
    assert!(!disposal.is_finished());
    assert!(service.start((), signal, lock).is_err());

    complete.send(()).unwrap();
    assert!(disposal.await.unwrap().cleanup_failures.is_empty());
}

#[tokio::test]
async fn timeout_leaves_the_instance_lock_with_the_live_tail() {
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let ctx = runtime.context();
    let (complete, tail) = oneshot::channel();
    let (completed, exited) = oneshot::channel();
    let launcher = Box::new(move |_, _: watch::Receiver<bool>| {
        Box::pin(async move {
            tail.await.unwrap();
            completed.send(()).unwrap();
            Ok(())
        }) as SchedulerFuture
    });
    let fiber = ctx
        .spawn(PreparedPlugin::prepare(SchedulerPlugin::new(), (launcher, Duration::ZERO)).unwrap())
        .await
        .unwrap();
    let service = ctx.get::<SchedulerService>().unwrap();
    let (_parent, signal) = watch::channel(false);
    let lock = Arc::new(tempfile::tempfile().unwrap());
    let live = Arc::downgrade(&lock);
    service
        .call(|service, _| service.start((), signal, lock))
        .unwrap()
        .unwrap();

    assert!(matches!(
        service
            .call_async(|service, _| async move { service.drain().await })
            .await
            .unwrap(),
        Err(DrainError::TimedOut)
    ));
    assert!(live.upgrade().is_some());
    let report = fiber.dispose().await.unwrap();
    assert_eq!(report.cleanup_failures.len(), 1);
    assert!(live.upgrade().is_some());

    complete.send(()).unwrap();
    exited.await.unwrap();
    tokio::time::timeout(Duration::from_secs(2), async {
        while live.upgrade().is_some() {
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
}
