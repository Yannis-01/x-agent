use super::*;
#[tokio::test]
async fn rejected_recursive_wait_keeps_the_detached_drop_cleanup_responsibility() {
    let runtime = crate::Runtime::new(tokio::runtime::Handle::current());
    let generation = Generation::new(tokio::runtime::Handle::current(), None);
    let clean = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let count = clean.clone();
    let handle = generation
        .register("detached", move || async move {
            count.fetch_add(1, Ordering::SeqCst);
            Ok::<_, std::io::Error>(())
        })
        .unwrap()
        .reject_wait(|| true);
    let detached = OwnedCleanup {
        handle,
        runtime_id: runtime.context().inner.id,
        observations: runtime.observations().clone(),
    }
    .detach()
    .unwrap();
    assert!(matches!(
        detached.dispose().await.unwrap_err().kind(),
        crate::CleanupFailureKind::RecursiveWait
    ));
    assert_eq!(clean.load(Ordering::SeqCst), 0);
    drop(detached);
    tokio::time::timeout(std::time::Duration::from_secs(2), async {
        while clean.load(Ordering::SeqCst) == 0 {
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    assert_eq!(clean.load(Ordering::SeqCst), 1);
}
