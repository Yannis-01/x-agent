use super::*;
use std::time::Duration;
#[tokio::test]
async fn new_session_gets_capacity_before_a_busy_sessions_queued_work() {
    let quota = FairQuota::new(2);
    let first = quota.acquire("busy").await.unwrap();
    let second = quota.acquire("busy").await.unwrap();
    let q = quota.clone();
    let queued = tokio::spawn(async move { q.acquire("busy").await });
    tokio::task::yield_now().await;
    let q = quota.clone();
    let newcomer = tokio::spawn(async move { q.acquire("new").await });
    tokio::task::yield_now().await;
    drop(first);
    let new_permit = tokio::time::timeout(Duration::from_secs(1), newcomer)
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    assert!(!queued.is_finished());
    drop(new_permit);
    drop(second);
    drop(queued.await.unwrap().unwrap());
}
#[tokio::test]
async fn cancelled_waiter_does_not_leak_capacity_or_block_another_session() {
    let quota = FairQuota::new(1);
    let running = quota.acquire("running").await.unwrap();
    let q = quota.clone();
    let waiter = tokio::spawn(async move { q.acquire("cancelled").await });
    tokio::task::yield_now().await;
    waiter.abort();
    let _ = waiter.await;
    drop(running);
    let permit = tokio::time::timeout(Duration::from_secs(1), quota.acquire("other"))
        .await
        .unwrap()
        .unwrap();
    drop(permit);
    quota.close();
    assert!(matches!(
        quota.acquire("after-close").await,
        Err(HookError::Retired)
    ));
}

#[tokio::test]
async fn batch_admission_limits_total_running_and_queued_work_before_execution() {
    let quota = FairQuota::new(64);
    let tickets = quota.admit("busy", 320).unwrap();
    assert!(matches!(quota.admit("other", 1), Err(HookError::Overload)));
    {
        let state = quota.0.state.lock().unwrap();
        assert_eq!(state.running, 64);
        assert_eq!(
            state
                .lanes
                .values()
                .map(|lane| lane.queue.len())
                .sum::<usize>(),
            256
        );
    }
    drop(tickets);
    let permit = tokio::time::timeout(Duration::from_secs(1), quota.acquire("other"))
        .await
        .unwrap()
        .unwrap();
    drop(permit);
}
#[tokio::test]
async fn oversized_batch_is_rejected_atomically_and_leaves_capacity_available() {
    let quota = FairQuota::new(64);
    assert!(matches!(quota.admit("huge", 321), Err(HookError::Overload)));
    let state = quota.0.state.lock().unwrap();
    assert_eq!(state.running, 0);
    assert!(state.lanes.is_empty());
}

#[tokio::test]
async fn fair_share_waiters_cannot_exceed_queue_capacity_even_with_idle_global_slots() {
    let quota = FairQuota::new(64);
    let busy = quota.admit("busy", 40).unwrap();
    let other = quota.admit("other", 1).unwrap();
    let queued = quota.admit("busy", 256).unwrap();
    assert!(matches!(quota.admit("busy", 1), Err(HookError::Overload)));
    {
        let state = quota.0.state.lock().unwrap();
        assert!(state.running < 64);
        assert_eq!(
            state
                .lanes
                .values()
                .map(|lane| lane.queue.len())
                .sum::<usize>(),
            256
        );
    }
    drop(queued);
    drop(other);
    drop(busy);
}
