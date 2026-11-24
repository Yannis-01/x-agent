use super::*;

#[tokio::test]
async fn stop_can_be_requested_twice_and_does_not_claim_early_completion() {
    let (send, stopped) = oneshot::channel();
    let owner = Arc::new(StopSignal::new(send));
    let (complete, receiver) = watch::channel(None);
    let observer = WorkerTermination::new(&owner, receiver);
    observer.request();
    observer.clone().request();
    stopped.await.unwrap();
    assert!(!observer.is_complete());
    complete.send_replace(Some(Ok(())));
    observer.wait().await.unwrap();
    observer.wait().await.unwrap();
}

#[tokio::test]
async fn keeping_observer_does_not_keep_worker_alive() {
    let (send, stopped) = oneshot::channel();
    let owner = Arc::new(StopSignal::new(send));
    let (complete, receiver) = watch::channel(None);
    let observer = WorkerTermination::new(&owner, receiver);
    drop(owner);
    assert!(stopped.await.is_err());
    drop(complete);
    assert!(observer.wait().await.is_err());
}
