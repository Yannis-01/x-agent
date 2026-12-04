//! 验证凭据任务的停写范围，以及已进入凭据库的发布如何随代次收束。

use super::*;
use cordis_rs::sdk::PropertyContextExt as _;
use cordis_rs::{FiberState, PreparedPlugin, Runtime};
use std::{
    sync::{Mutex, mpsc},
    time::Duration,
};
use tokio::sync::oneshot;

#[tokio::test]
async fn primary_stop_only_stops_cleanup_until_global_shutdown() {
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let ctx = runtime.context();
    let (primary_stop, primary) = watch::channel(false);
    let (shutdown, global) = watch::channel(false);
    let fiber = ctx
        .spawn(PreparedPlugin::prepare(CredentialJobsPlugin, (primary, global)).unwrap())
        .await
        .unwrap();
    let jobs = ctx.get::<CredentialJobsService>().unwrap();
    let cleanup = jobs
        .call(|jobs, _| jobs.start_primary(|stop| tokio::spawn(wait_for_signal(stop))))
        .unwrap()
        .unwrap();
    let mut refresh = jobs
        .call(|jobs, _| jobs.start_process(|stop| tokio::spawn(wait_for_signal(stop))))
        .unwrap()
        .unwrap();

    primary_stop.send_replace(true);
    tokio::time::timeout(Duration::from_secs(2), cleanup)
        .await
        .unwrap()
        .unwrap();
    assert!(
        tokio::time::timeout(Duration::from_millis(20), &mut refresh)
            .await
            .is_err()
    );
    shutdown.send_replace(true);
    tokio::time::timeout(Duration::from_secs(2), refresh)
        .await
        .unwrap()
        .unwrap();
    assert!(fiber.dispose().await.unwrap().cleanup_failures.is_empty());
}

async fn wait_for_signal(mut signal: watch::Receiver<bool>) {
    let _ = signal.wait_for(|stop| *stop).await;
}

#[tokio::test]
async fn launcher_renewal_survives_primary_stop_and_joins_publication_on_shutdown() {
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let ctx = runtime.context();
    let (primary_stop, primary) = watch::channel(false);
    let (shutdown, global) = watch::channel(false);
    let fiber = ctx
        .spawn(PreparedPlugin::prepare(CredentialJobsPlugin, (primary, global)).unwrap())
        .await
        .unwrap();
    let jobs = ctx.get::<CredentialJobsService>().unwrap();
    primary_stop.send_replace(true);
    let (entered, wait_entered) = oneshot::channel();
    let (resume, wait_resume) = mpsc::channel();
    let entered = Mutex::new(Some(entered));
    let wait_resume = Mutex::new(wait_resume);
    let lease = Arc::new(std::net::TcpListener::bind("127.0.0.1:0").unwrap());
    let address = lease.local_addr().unwrap();
    let task = jobs
        .call(|jobs, _| {
            jobs.start_launcher_renewal(
                Arc::new(move || {
                    entered.lock().unwrap().take().unwrap().send(()).unwrap();
                    wait_resume
                        .lock()
                        .unwrap()
                        .recv_timeout(Duration::from_secs(5))
                        .map_err(io::Error::other)
                }),
                lease,
                Duration::ZERO,
            )
        })
        .unwrap()
        .unwrap();
    tokio::time::timeout(Duration::from_secs(2), wait_entered)
        .await
        .unwrap()
        .unwrap();
    shutdown.send_replace(true);
    let observer = fiber.clone();
    let retiring = tokio::spawn(async move { fiber.dispose().await.unwrap() });
    tokio::time::timeout(Duration::from_secs(2), async {
        while observer.state().state != FiberState::Unloading {
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    assert!(std::net::TcpListener::bind(address).is_err());
    assert!(!retiring.is_finished());
    resume.send(()).unwrap();
    assert!(task.await.is_ok());
    assert!(retiring.await.unwrap().cleanup_failures.is_empty());
    std::net::TcpListener::bind(address).unwrap();
}

#[tokio::test]
async fn disposing_credential_jobs_waits_for_an_inflight_emergency_publication() {
    let directory = tempfile::tempdir().unwrap();
    let lease = Arc::new(crate::service::lock_data_dir(directory.path()).unwrap());
    let issuer = ScopedOperatorToken::new("127.0.0.1:83".parse().unwrap(), lease);
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let ctx = runtime.context();
    let (_stop_primary, primary) = watch::channel(false);
    let (_shutdown, global) = watch::channel(false);
    let fiber = ctx
        .spawn(PreparedPlugin::prepare(CredentialJobsPlugin, (primary, global)).unwrap())
        .await
        .unwrap();
    // Retain the old backend to test its admission gate after Cordis starts withdrawal.
    let jobs = ctx
        .reflect()
        .get::<CredentialJobsService>(cordis_rs::ServiceVisibility::Published)
        .unwrap()
        .unwrap();
    let (entered, wait_entered) = oneshot::channel();
    let (resume, wait_resume) = mpsc::channel();
    let entered = Mutex::new(Some(entered));
    let wait_resume = Mutex::new(wait_resume);
    let publish = Arc::new(move |_, _: &str, _| {
        entered
            .lock()
            .unwrap()
            .take()
            .expect("refresh must only publish once")
            .send(())
            .unwrap();
        wait_resume
            .lock()
            .unwrap()
            .recv_timeout(Duration::from_secs(5))
            .map_err(io::Error::other)
    });
    let refresh = jobs.start_emergency(issuer, publish).unwrap();
    tokio::time::timeout(Duration::from_secs(2), wait_entered)
        .await
        .unwrap()
        .unwrap();

    let observer = fiber.clone();
    let retiring = tokio::spawn(async move { fiber.dispose().await.unwrap() });
    tokio::time::timeout(Duration::from_secs(2), async {
        while observer.state().state != FiberState::Unloading {
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    assert!(!retiring.is_finished());
    assert!(
        jobs.start_process(|_| panic!("retired job started"))
            .is_err()
    );
    resume.send(()).unwrap();
    assert!(
        tokio::time::timeout(Duration::from_secs(2), retiring)
            .await
            .unwrap()
            .unwrap()
            .cleanup_failures
            .is_empty()
    );
    assert!(refresh.await.is_ok());
}
