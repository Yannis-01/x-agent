use super::*;
use std::sync::atomic::{AtomicUsize, Ordering};
use tokio::sync::Notify;

#[tokio::test]
async fn dropping_handles_preserves_reverse_cleanup_order() {
    let generation = Generation::new(Handle::current(), None);
    let order = Arc::new(Mutex::new(Vec::new()));
    for value in 0..3 {
        let order = order.clone();
        let effect = generation
            .register("ordered", move || async move {
                order.lock().unwrap().push(value);
                Ok::<_, std::io::Error>(())
            })
            .unwrap();
        drop(effect);
    }
    assert!(order.lock().unwrap().is_empty());

    assert!(generation.close().await.is_empty());
    assert_eq!(*order.lock().unwrap(), [2, 1, 0]);
    assert!(generation.close().await.is_empty());
}

#[tokio::test]
async fn closing_the_gate_cancels_and_rejects_publication() {
    let generation = Generation::new(Handle::current(), None);
    let signal = generation.cancellation();
    let next = signal.clone();
    let waiter = tokio::spawn(async move { next.cancelled().await });
    assert!(!signal.is_cancelled());

    generation.seal();
    waiter.await.unwrap();
    assert!(signal.is_cancelled());
    assert!(generation.with_open(|| panic!("gate reopened")).is_err());
    let result = generation.register_with(
        "closed",
        Box::new(|| Box::pin(async { panic!("unregistered cleanup ran") })),
        || -> Result<(), std::io::Error> { panic!("publication crossed closed gate") },
    );
    assert!(matches!(result, Err(RegistrationError::Closed(_))));
    assert!(generation.close().await.is_empty());
}

#[tokio::test]
async fn rejected_publication_does_not_acquire_cleanup_ownership() {
    let generation = Generation::new(Handle::current(), None);
    let result = generation.register_with(
        "rejected",
        Box::new(|| Box::pin(async { panic!("cleanup of rejected candidate ran") })),
        || Err::<(), _>("duplicate"),
    );
    assert!(matches!(
        result,
        Err(RegistrationError::Publish("duplicate"))
    ));
    assert!(generation.close().await.is_empty());
}

#[tokio::test]
async fn cancelling_dispose_waiter_does_not_cancel_the_owned_cleanup() {
    let generation = Generation::new(Handle::current(), None);
    let entered = Arc::new(Notify::new());
    let release = Arc::new(Notify::new());
    let calls = Arc::new(AtomicUsize::new(0));
    let effect = generation
        .register("pending", {
            let entered = entered.clone();
            let release = release.clone();
            let calls = calls.clone();
            move || async move {
                calls.fetch_add(1, Ordering::SeqCst);
                entered.notify_one();
                release.notified().await;
                Ok::<_, std::io::Error>(())
            }
        })
        .unwrap();
    let waiter = tokio::spawn({
        let effect = effect.clone();
        async move { effect.dispose().await }
    });
    entered.notified().await;
    waiter.abort();
    assert!(waiter.await.unwrap_err().is_cancelled());

    let closing = tokio::spawn({
        let generation = generation.clone();
        async move { generation.close().await }
    });
    generation.cancelled().await;
    assert!(!closing.is_finished());
    release.notify_one();
    assert!(closing.await.unwrap().is_empty());
    assert!(effect.dispose().await.is_ok());
    assert_eq!(calls.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn cleanup_continues_after_error_and_panic() {
    let generation = Generation::new(Handle::current(), None);
    let performed = Arc::new(AtomicUsize::new(0));
    generation
        .register("first", {
            let performed = performed.clone();
            move || async move {
                performed.fetch_add(1, Ordering::SeqCst);
                Ok::<_, std::io::Error>(())
            }
        })
        .unwrap();
    generation
        .register("failure", || async {
            Err::<(), _>(std::io::Error::other("test"))
        })
        .unwrap();
    generation
        .register("panic", || async {
            panic!("cleanup panic");
            #[allow(unreachable_code)]
            Ok::<_, std::io::Error>(())
        })
        .unwrap();

    let failures = generation.close().await;
    assert_eq!(failures.len(), 2);
    assert_eq!(failures[0].label(), "panic");
    assert_eq!(failures[1].label(), "failure");
    assert!(matches!(failures[0].kind(), CleanupFailureKind::Panicked));
    assert!(matches!(failures[1].kind(), CleanupFailureKind::Action(_)));
    assert_eq!(performed.load(Ordering::SeqCst), 1);
    assert!(Arc::ptr_eq(&failures, &generation.close().await));
}

#[tokio::test]
async fn cleanup_continues_when_a_panicking_payload_also_panics_on_drop() {
    struct PanicsOnDrop;

    impl Drop for PanicsOnDrop {
        fn drop(&mut self) {
            panic!("panic payload destructor");
        }
    }

    let generation = Generation::new(Handle::current(), None);
    let performed = Arc::new(AtomicUsize::new(0));
    let counter = performed.clone();
    generation
        .register("after", move || async move {
            counter.fetch_add(1, Ordering::SeqCst);
            Ok::<_, std::io::Error>(())
        })
        .unwrap();
    generation
        .register("panic", || async {
            std::panic::panic_any(PanicsOnDrop);
            #[allow(unreachable_code)]
            Ok::<_, std::io::Error>(())
        })
        .unwrap();

    let failures = tokio::time::timeout(std::time::Duration::from_secs(1), generation.close())
        .await
        .expect("一次错误不能卡住代次清理");
    assert_eq!(failures.len(), 1);
    assert!(matches!(failures[0].kind(), CleanupFailureKind::Panicked));
    assert_eq!(performed.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn recursive_disposal_rejects_waiting_for_the_same_occurrence() {
    let generation = Generation::new(Handle::current(), None);
    let (send, receive) = tokio::sync::oneshot::channel::<EffectHandle>();
    let effect = generation
        .register("recursive", move || async move {
            let handle = receive.await.unwrap();
            let failure = handle.dispose().await.unwrap_err();
            assert!(matches!(failure.kind(), CleanupFailureKind::RecursiveWait));
            Ok::<_, std::io::Error>(())
        })
        .unwrap();
    send.send(effect.clone()).unwrap();

    assert!(effect.dispose().await.is_ok());
    assert!(generation.close().await.is_empty());
}

#[tokio::test]
async fn a_cleanup_cycle_is_rejected_without_stopping_other_effects() {
    let generation = Generation::new(Handle::current(), None);
    let (send_first, receive_first) = tokio::sync::oneshot::channel::<EffectHandle>();
    let (send_second, receive_second) = tokio::sync::oneshot::channel::<EffectHandle>();
    let first = generation
        .register("first", move || async move {
            receive_second.await.unwrap().dispose().await?;
            Ok::<_, CleanupFailure>(())
        })
        .unwrap();
    let second = generation
        .register("second", move || async move {
            let failure = receive_first.await.unwrap().dispose().await.unwrap_err();
            assert!(matches!(failure.kind(), CleanupFailureKind::RecursiveWait));
            Ok::<_, CleanupFailure>(())
        })
        .unwrap();
    send_first.send(first.clone()).unwrap();
    send_second.send(second).unwrap();

    tokio::time::timeout(std::time::Duration::from_secs(1), first.dispose())
        .await
        .expect("递归清理不能阻塞领取者")
        .unwrap();
    assert!(generation.close().await.is_empty());
}

#[tokio::test]
async fn accepted_publication_is_paired_with_one_cleanup() {
    let generation = Generation::new(Handle::current(), None);
    let visible = Arc::new(AtomicBool::new(false));
    let observer = visible.clone();
    let cleanup: Cleanup = Box::new(move || {
        Box::pin(async move {
            assert!(observer.swap(false, Ordering::SeqCst));
            Ok(())
        })
    });
    let publication = || {
        assert!(!visible.swap(true, Ordering::SeqCst));
        Ok::<_, std::io::Error>("published")
    };
    let (status, effect) = generation
        .register_with("visible", cleanup, publication)
        .unwrap();
    assert_eq!(status, "published");
    assert!(visible.load(Ordering::SeqCst));

    let (closed, disposed) = tokio::join!(generation.close(), effect.dispose());
    assert!(closed.is_empty());
    assert!(disposed.is_ok());
    assert!(!visible.load(Ordering::SeqCst));
}

use crate::test_subprocess as subprocess;
#[test]
fn deeply_nested_groups_admit_work_without_rechecking_ancestor_trees() {
    const MARKER: &str = "CORDIS_DEEP_GROUP_CHILD";
    if std::env::var_os(MARKER).is_none() {
        subprocess::run(
            "effect::tests::deeply_nested_groups_admit_work_without_rechecking_ancestor_trees",
            MARKER,
        );
        return;
    }
    println!("CORDIS_SUBPROCESS_EXECUTED");
    let runtime = tokio::runtime::Builder::new_current_thread()
        .build()
        .unwrap();
    let mut groups = vec![Generation::new(runtime.handle().clone(), None)];
    for _ in 0..80 {
        groups.push(groups.last().unwrap().descendant());
    }
    assert!(!groups.last().unwrap().is_cancelled());
    assert!(
        groups
            .last()
            .unwrap()
            .register("leaf", || async { Ok::<_, std::io::Error>(()) })
            .is_ok()
    );
    groups[0].seal();
    assert!(groups.last().unwrap().is_cancelled());
    assert!(
        groups
            .last()
            .unwrap()
            .register("revoked", || async { Ok::<_, std::io::Error>(()) })
            .is_err()
    );
}
