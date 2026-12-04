//! 验证关闭插件会停止维护任务，并等已经接纳的写入收束。

use background_jobs_contracts::services::FileMaintenanceService;
use codeagent_plugin_background_jobs::background::FileMaintenancePlugin;
use cordis_plugin_sdk::sdk::PropertyContextExt as _;
use cordis_plugin_sdk::{PreparedPlugin, Runtime};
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
    // Test the job registry rejection during retirement independently of Cordis call admission.
    let jobs = ctx
        .reflect()
        .get::<FileMaintenanceService>(cordis_plugin_sdk::ServiceVisibility::Published)
        .unwrap()
        .unwrap();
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
    let jobs = ctx.get::<FileMaintenanceService>().unwrap();
    let start = || {
        jobs.call(|jobs, _| {
            jobs.start(|mut stop| {
                tokio::spawn(async move {
                    stop.wait_for(|stopped| *stopped).await.unwrap();
                })
            })
        })
        .unwrap()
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
    assert!(ctx.get::<FileMaintenanceService>().is_ok());
    assert!(fiber.dispose().await.unwrap().cleanup_failures.is_empty());
}

#[tokio::test]
async fn wasi_health_reports_job_failure_in_stop_and_disposal_report() {
    use background_jobs_contracts::services::{WasiHealthConfig, WasiHealthService};
    use codeagent_plugin_background_jobs::background::WasiHealthPlugin;
    use std::{io, sync::Arc};
    let runtime = cordis_plugin_sdk::Runtime::new(tokio::runtime::Handle::current());
    let ctx = runtime.context();
    let (_primary, signal) = tokio::sync::watch::channel(false);
    let lease = Arc::new(std::fs::File::open(std::env::current_exe().unwrap()).unwrap());
    let config = WasiHealthConfig {
        job: Box::new(|mut stop| {
            Box::pin(async move {
                let _ = stop.wait_for(|value| *value).await;
                Err(io::Error::other("probe task failed"))
            })
        }),
        primary: signal,
        lease,
    };
    let fiber = ctx
        .spawn(cordis_plugin_sdk::PreparedPlugin::prepare(WasiHealthPlugin, config).unwrap())
        .await
        .unwrap();
    let service = ctx.get::<WasiHealthService>().unwrap();
    assert!(
        service
            .call_async(|service, _| async move { service.stop_and_join().await })
            .await
            .unwrap()
            .is_err()
    );
    let report = fiber.dispose().await.unwrap();
    assert!(matches!(report.cleanup_failures.as_ref(), [failure]
        if matches!(failure.kind(), cordis_plugin_sdk::CleanupFailureKind::Action(error) if error.is::<io::Error>())));
}

#[tokio::test]
async fn launch_callback_can_reenter_the_same_public_service() {
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let ctx = runtime.context();
    let (_parent, signal) = watch::channel(false);
    let fiber = ctx
        .spawn(PreparedPlugin::prepare(FileMaintenancePlugin, signal).unwrap())
        .await
        .unwrap();
    let jobs = ctx.get::<FileMaintenanceService>().unwrap();
    let nested = jobs.clone();
    let completion = jobs
        .call(|jobs, _| {
            jobs.start(move |_| {
                let child = nested
                    .call(|nested, _| nested.start(|_| tokio::spawn(async {})))
                    .unwrap()
                    .unwrap();
                tokio::spawn(async move {
                    child.await.unwrap();
                })
            })
        })
        .unwrap()
        .unwrap();
    completion.await.unwrap();
    fiber.dispose().await.unwrap();
}

#[tokio::test]
async fn a_panicking_launch_callback_does_not_poison_or_leak_the_registry() {
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let ctx = runtime.context();
    let (_parent, signal) = watch::channel(false);
    let fiber = ctx
        .spawn(PreparedPlugin::prepare(FileMaintenancePlugin, signal).unwrap())
        .await
        .unwrap();
    let jobs = ctx.get::<FileMaintenanceService>().unwrap();
    assert!(
        std::panic::catch_unwind(std::panic::AssertUnwindSafe(
            || jobs.call(|jobs, _| jobs.start(|_| panic!("fixture launch failure")))
        ))
        .is_err()
    );
    jobs.call(|jobs, _| jobs.start(|_| tokio::spawn(async {})))
        .unwrap()
        .unwrap()
        .await
        .unwrap();
    fiber.dispose().await.unwrap();
}
