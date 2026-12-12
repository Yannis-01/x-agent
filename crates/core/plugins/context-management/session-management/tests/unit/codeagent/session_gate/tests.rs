//! `ActiveSessions` 的单元测试：代次、许可、关闭排空、取消重试与陈旧许可。

use super::*;
use core_contracts::SessionId;
use std::sync::Arc;

fn sid() -> SessionId {
    SessionId::from("s")
}

/// 新建会话得到代次 1；同 ID 再次打开得到新代次（旧代次不会复用）。
#[test]
fn opening_a_session_issues_a_new_generation() {
    let gate = ActiveSessions::new();
    let first = gate.open(&sid());
    assert!(first > 0);
    assert!(gate.is_active(&sid()));
    assert_eq!(gate.generation(&sid()), Some(first));
    let second = gate.open(&sid());
    assert!(second > first, "同 ID 重新打开必须得到更新的代次");
    assert_eq!(gate.generation(&sid()), Some(second));
}

/// 关闭期间不再发许可；释放后条目消失，也不再发许可。
#[test]
fn a_permit_is_refused_while_closing_and_after_release() {
    let gate = Arc::new(ActiveSessions::new());
    gate.open(&sid());
    let permit = gate
        .try_permit(&sid())
        .expect("open session issues permits");
    assert_eq!(gate.outstanding(&sid()), 1);
    let generation = gate.begin_closing(&sid()).expect("session is registered");
    assert!(!gate.is_active(&sid()));
    assert!(gate.try_permit(&sid()).is_none());
    drop(permit);
    gate.release(&sid(), generation);
    assert!(gate.try_permit(&sid()).is_none());
    assert_eq!(gate.generation(&sid()), None);
}

/// 排空要等全部已发出的许可归还，而不是等第一个。
#[tokio::test]
async fn drain_waits_for_every_outstanding_permit() {
    let gate = Arc::new(ActiveSessions::new());
    gate.open(&sid());
    let first = gate.try_permit(&sid()).unwrap();
    let second = gate.try_permit(&sid()).unwrap();
    let generation = gate.begin_closing(&sid()).unwrap();
    let waiting = {
        let gate = gate.clone();
        let session = sid();
        tokio::spawn(async move { gate.drain(&session, generation).await })
    };
    for _ in 0..10 {
        tokio::task::yield_now().await;
    }
    assert!(
        !waiting.is_finished(),
        "还有许可未归还时 drain 必须继续等待"
    );
    drop(first);
    for _ in 0..10 {
        tokio::task::yield_now().await;
    }
    assert!(!waiting.is_finished(), "归还一个许可不足以排空");
    drop(second);
    waiting.await.unwrap();
    assert_eq!(gate.outstanding(&sid()), 0);
}

/// 关闭被取消后可以重试：再次 begin_closing 返回同一代次，排空后仍能释放。
#[tokio::test]
async fn a_cancelled_close_can_be_retried() {
    let gate = Arc::new(ActiveSessions::new());
    gate.open(&sid());
    let permit = gate.try_permit(&sid()).unwrap();
    let generation = gate.begin_closing(&sid()).unwrap();
    let first = {
        let gate = gate.clone();
        let session = sid();
        tokio::spawn(async move { gate.drain(&session, generation).await })
    };
    for _ in 0..5 {
        tokio::task::yield_now().await;
    }
    first.abort();
    let _ = first.await;
    drop(permit);
    assert_eq!(
        gate.begin_closing(&sid()),
        Some(generation),
        "重试沿用同一代次"
    );
    gate.drain(&sid(), generation).await;
    gate.release(&sid(), generation);
    assert!(!gate.is_active(&sid()));
}

/// 旧代次的许可迟到归还时不得影响新代次的计数。
#[test]
fn a_stale_permit_release_does_not_touch_the_new_generation() {
    let gate = Arc::new(ActiveSessions::new());
    let first = gate.open(&sid());
    let stale = gate.try_permit(&sid()).unwrap();
    let generation = gate.begin_closing(&sid()).unwrap();
    assert_eq!(generation, first);
    // 真实路径会先排空再释放；这里直接释放，专门验证旧许可迟到归还的鲁棒性。
    gate.release(&sid(), generation);
    let second = gate.open(&sid());
    assert_ne!(first, second, "回收后重新打开也不得复用旧代次");
    let fresh = gate.try_permit(&sid()).unwrap();
    assert_eq!(gate.outstanding(&sid()), 1);
    drop(stale);
    assert_eq!(gate.outstanding(&sid()), 1, "旧代次归还不得扣减新代次");
    assert_eq!(fresh.generation(), second);
}

/// 许可在提前返回/作用域退出时也会归还（RAII）。
#[test]
fn permits_are_returned_on_drop() {
    let gate = Arc::new(ActiveSessions::new());
    gate.open(&sid());
    fn early_return(gate: &Arc<ActiveSessions>, session: &SessionId) -> bool {
        let _permit = gate.try_permit(session).unwrap();
        true
    }
    assert!(early_return(&gate, &sid()));
    assert_eq!(gate.outstanding(&sid()), 0);
}

/// 并发申请与释放后计数归零。
#[tokio::test]
async fn concurrent_permits_are_all_counted() {
    let gate = Arc::new(ActiveSessions::new());
    gate.open(&sid());
    let handles: Vec<_> = (0..8)
        .map(|_| {
            let gate = gate.clone();
            let session = sid();
            tokio::spawn(async move {
                let _permit = gate.try_permit(&session).unwrap();
                tokio::task::yield_now().await;
            })
        })
        .collect();
    for handle in handles {
        handle.await.unwrap();
    }
    assert_eq!(gate.outstanding(&sid()), 0);
}

#[test]
fn cleanup_and_parallel_restore_cannot_claim_the_same_session() {
    let gate = super::ArchiveGate::default();
    let id = core_contracts::SessionId::from("restore");
    let one = gate.opening(&id).unwrap();
    let two = gate.opening(&id).unwrap();
    drop(one);
    assert!(gate.cleaning(&id).is_none());
    drop(two);
    let cleanup = gate.cleaning(&id).unwrap();
    assert!(gate.opening(&id).is_err());
    assert!(gate.cleaning(&id).is_none());
    assert!(
        gate.opening(&core_contracts::SessionId::from("other"))
            .is_ok()
    );
    drop(cleanup);
    assert!(gate.opening(&id).is_ok());
}
