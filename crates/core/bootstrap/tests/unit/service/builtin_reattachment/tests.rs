use super::verify_until_stop;
use std::{
    future,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};
use tokio::sync::oneshot;

#[tokio::test]
async fn ready_stop_does_not_start_verification() {
    let started = Arc::new(AtomicBool::new(false));
    let verify_started = Arc::clone(&started);
    let verified = verify_until_stop(
        move || {
            verify_started.store(true, Ordering::Relaxed);
            Ok(())
        },
        future::ready(()),
    )
    .await
    .unwrap();

    assert_eq!(verified, None);
    assert!(!started.load(Ordering::Relaxed));
}

#[tokio::test]
async fn stop_during_verification_waits_for_readers_and_discards_the_result() {
    let (started, wait_started) = oneshot::channel();
    let (release, wait_release) = oneshot::channel();
    let (stop, wait_stop) = oneshot::channel();
    let (observed, wait_observed) = oneshot::channel();
    let startup = tokio::spawn(verify_until_stop(
        move || {
            started.send(()).unwrap();
            wait_release.blocking_recv().unwrap();
            Ok(42)
        },
        async {
            wait_stop.await.unwrap();
            observed.send(()).unwrap();
        },
    ));

    tokio::time::timeout(Duration::from_secs(5), wait_started)
        .await
        .unwrap()
        .unwrap();
    stop.send(()).unwrap();
    tokio::time::timeout(Duration::from_secs(5), wait_observed)
        .await
        .unwrap()
        .unwrap();
    assert!(!startup.is_finished());
    release.send(()).unwrap();
    assert_eq!(startup.await.unwrap().unwrap(), None);
}
