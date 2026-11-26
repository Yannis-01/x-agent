//! 验证关闭插件会停止维护任务，并等已经接纳的写入收束。

use agent_background::FileMaintenancePlugin;
use agent_service_contracts::FileMaintenanceService;
use cordis_kernel::{PreparedPlugin, Runtime};
use tokio::sync::{oneshot, watch};

#[tokio::test]
async fn retirement_stops_jobs_and_waits_for_their_persistent_tail() {
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let ctx = runtime.context();
    let (_parent, signal) = watch::channel(false);
    let fiber = ctx
        .spawn(PreparedPlugin::prepare(FileMaintenancePlugin, signal).unwrap())
        .await
        .unwrap();
    let jobs = ctx.try_service::<FileMaintenanceService>().unwrap();
    let (seen_stop, stopped) = oneshot::channel();
    let (commit, committed) = oneshot::channel();
    let completion = jobs
        .start(|mut stop| {
            tokio::spawn(async move {
                stop.wait_for(|stopped| *stopped).await.unwrap();
                seen_stop.send(()).unwrap();
                committed.await.unwrap();
            })
        })
        .unwrap();

    let retire = tokio::spawn(async move { fiber.dispose().await.unwrap() });
    stopped.await.unwrap();
    assert!(!retire.is_finished());
    assert!(jobs.start(|_| panic!("退役代次不得启动新任务")).is_err());
    commit.send(()).unwrap();
    assert!(retire.await.unwrap().cleanup_failures.is_empty());
    assert!(completion.await.is_ok());
}

#[tokio::test]
async fn primary_write_stop_reaches_all_jobs_without_retiring_the_plugin() {
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let ctx = runtime.context();
    let (primary, signal) = watch::channel(false);
    let fiber = ctx
        .spawn(PreparedPlugin::prepare(FileMaintenancePlugin, signal).unwrap())
        .await
        .unwrap();
    let jobs = ctx.try_service::<FileMaintenanceService>().unwrap();
    let start = || {
        jobs.start(|mut stop| {
            tokio::spawn(async move {
                stop.wait_for(|stopped| *stopped).await.unwrap();
            })
        })
        .unwrap()
    };
    let first = start();
    let second = start();
    primary.send_replace(true);
    tokio::time::timeout(std::time::Duration::from_secs(2), async {
        first.await.unwrap();
        second.await.unwrap();
    })
    .await
    .unwrap();
    assert!(ctx.try_service::<FileMaintenanceService>().is_ok());
    assert!(fiber.dispose().await.unwrap().cleanup_failures.is_empty());
}
