use super::DetachedWrites;

#[tokio::test]
async fn background_waiters_resume_after_maintenance_or_stop_without_admission() {
    let writes = DetachedWrites::default();
    let (stop, mut signal) = tokio::sync::watch::channel(false);
    writes.pause();
    let mut waiting = Box::pin(writes.wait_admit(&mut signal));
    assert!(futures_util::poll!(&mut waiting).is_pending());
    writes.resume();
    let admitted = waiting.await.unwrap();
    writes.pause();
    let idle = writes.wait_for_idle();
    tokio::pin!(idle);
    assert!(futures_util::poll!(&mut idle).is_pending());
    drop(admitted);
    idle.await;
    let mut paused = Box::pin(writes.wait_admit(&mut signal));
    assert!(futures_util::poll!(&mut paused).is_pending());
    stop.send_replace(true);
    assert!(paused.await.is_none());
}

#[tokio::test]
async fn closed_shutdown_channel_rejects_background_work_even_when_not_paused() {
    let gate = DetachedWrites::default();
    let (stop, mut signal) = tokio::sync::watch::channel(false);
    drop(stop);
    assert!(gate.wait_admit(&mut signal).await.is_none());
}

#[tokio::test]
async fn a_pending_body_observes_maintenance_even_if_it_ends_between_polls() {
    let writes = DetachedWrites::default();
    let old_epoch = writes.body_epoch().unwrap();
    let paused = writes.wait_until_paused(old_epoch);
    tokio::pin!(paused);
    assert!(futures_util::poll!(&mut paused).is_pending());

    // 模拟正文读取未再次被调度，维护已经完整进入并退出。
    writes.pause();
    writes.resume();
    assert!(futures_util::poll!(&mut paused).is_ready());
    assert!(writes.admit_at(old_epoch).is_none());

    let new_epoch = writes.body_epoch().unwrap();
    assert!(writes.admit_at(new_epoch).is_some());
    // 已升级的会话在退出维护后可按最新状态接纳新的控制帧。
    assert!(writes.admit().is_some());
}

#[tokio::test]
async fn maintenance_pauses_new_writes_and_waits_for_already_admitted_work() {
    let writes = DetachedWrites::default();
    let admitted = writes.admit().unwrap();
    writes.pause();
    assert!(writes.admit().is_none());
    let wait = writes.wait_for_idle();
    tokio::pin!(wait);
    assert!(futures_util::poll!(&mut wait).is_pending());
    drop(admitted);
    wait.await;
    writes.resume();
    assert!(writes.admit().is_some());
    writes.close_and_drain().await;
    writes.resume();
    assert!(writes.admit().is_none());
}

#[test]
fn permits_recognize_only_their_actual_issuing_gate() {
    let issuer = DetachedWrites::default();
    let clone = issuer.clone();
    let foreign = DetachedWrites::default();
    let permit = issuer.admit().unwrap();
    assert!(permit.belongs_to(&issuer));
    assert!(permit.belongs_to(&clone));
    assert!(!permit.belongs_to(&foreign));
}
