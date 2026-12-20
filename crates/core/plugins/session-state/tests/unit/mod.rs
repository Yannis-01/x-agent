//! 在真实状态提交边界收集通知，验证重入、顺序与可见性。
mod events;
mod queue;
mod recovery;
mod state;
#[path = "../support/mod.rs"]
mod support;

use crate::{events::Notice, state::Store};
use core_contracts::SessionId;
use session_state_contracts::*;
use std::sync::{Arc, Mutex, OnceLock};
use support::{claim, command, prompt};

/// 收集业务已提交的通知。
fn observed() -> (Store, Arc<Mutex<Vec<Notice>>>) {
    let events = Arc::new(Mutex::new(vec![]));
    let captured = events.clone();
    let state = Store::new(None, move |event| captured.lock().unwrap().push(event)).unwrap();
    (state, events)
}

/// 命令就绪仅唤醒一次，释放时只向真实后继发送内部提示。
#[test]
fn immediate_command_wakes_once_and_unblocks_only_real_followers() {
    for follow in [true, false] {
        let (state, events) = observed();
        let sid = SessionId::from("sid");
        state.enqueue(command()).unwrap();
        for _ in 0..2 {
            assert_eq!(
                state.list(&sid).unwrap().ready_command.as_deref(),
                Some("C")
            );
        }
        let initial = std::mem::take(&mut *events.lock().unwrap());
        assert!(
            matches!(&initial[..],[Notice::Consumed(c),Notice::Ready(r)] if c.items.len()==1 && c.items[0].submission_id == "C" && r.head == "C")
        );
        if follow {
            state
                .enqueue(EnqueueRequest {
                    source: WorkSource::Internal,
                    display: None,
                    ..prompt("I")
                })
                .unwrap();
        }
        let work = state.acquire(claim("C")).unwrap().pop().unwrap();
        state.consume(&[&work.work_token]).unwrap();
        state.abort(&sid).unwrap();
        assert!(events.lock().unwrap().is_empty());
        state.release(work.work_token).unwrap();
        let events = events.lock().unwrap();
        if follow {
            assert!(matches!(&events[..],[Notice::Ready(r)] if r.head=="I"));
        } else {
            assert!(events.is_empty());
        }
    }
}

/// 混合批次只消费可见项，确认失败不得产生额外事实。
#[test]
fn consume_is_atomic_and_precedes_snapshot() {
    let (state, events) = observed();
    for req in [
        prompt("P1"),
        EnqueueRequest {
            source: WorkSource::Internal,
            display: None,
            ..prompt("I")
        },
        prompt("P2"),
    ] {
        state.enqueue(req).unwrap();
    }
    assert_eq!(
        events
            .lock()
            .unwrap()
            .iter()
            .filter(|e| matches!(e,Notice::Ready(r) if r.head=="P1"))
            .count(),
        3
    );
    let batch = state.acquire(claim("P1")).unwrap();
    events.lock().unwrap().clear();
    let tokens = batch.iter().map(|w| &w.work_token).collect::<Vec<_>>();
    assert_eq!(
        state.consume(&[tokens[0], tokens[2]]),
        Err(StateError::InvalidBatch)
    );
    assert!(events.lock().unwrap().is_empty());
    state.consume(&tokens).unwrap();
    assert_eq!(state.consume(&tokens), Err(StateError::AlreadyConsumed));
    for w in batch {
        state.release(w.work_token).unwrap();
    }
    let events = events.lock().unwrap();
    assert!(
        matches!(&events[..],[Notice::Consumed(c),Notice::Snapshot(s)] if s.queue.is_empty() && c.items.iter().map(|i|i.submission_id.as_str()).collect::<Vec<_>>()==["P2"])
    );
}

/// 立即启动项退回等待时首次公开，重领后拒绝只清理展示。
#[test]
fn rejected_and_retried_inputs_never_emit_consumed() {
    let (state, events) = observed();
    let sid = SessionId::from("sid");
    state.enqueue(prompt("P")).unwrap();
    let work = state.acquire(claim("P")).unwrap().pop().unwrap();
    events.lock().unwrap().clear();
    state.requeue(work.work_token).unwrap();
    assert!(matches!(&events.lock().unwrap()[..],
        [Notice::Snapshot(s), ..] if s.queue.len() == 1 && s.queue[0].submission_id == "P"
    ));
    events.lock().unwrap().clear();
    state
        .transition_status(&sid, SessionStatus::Busy, SessionStatus::Idle)
        .unwrap();
    let work = state.acquire(claim("P")).unwrap().pop().unwrap();
    assert!(
        events
            .lock()
            .unwrap()
            .iter()
            .all(|e| matches!(e, Notice::Ready(_) | Notice::Status(_)))
    );
    events.lock().unwrap().clear();
    state.release(work.work_token).unwrap();
    assert!(matches!(&events.lock().unwrap()[..],[Notice::Snapshot(s)] if s.queue.is_empty()));
}

/// 监听器同步回查及领取时，新事件必须排在本次提交之后。
#[test]
fn listener_can_reenter_after_commit() {
    let owner = Arc::new(OnceLock::<Store>::new());
    let callback = Arc::downgrade(&owner);
    let events = Arc::new(Mutex::new(vec![]));
    let observed = events.clone();
    let state = Store::new(None, move |event| {
        if let Notice::Ready(r) = &event {
            let api = callback.upgrade().unwrap();
            let api = api.get().unwrap();
            assert_eq!(api.list(&r.session_id).unwrap().items[0].id, r.head);
            let work = api.acquire(claim(&r.head)).unwrap().pop().unwrap();
            api.release(work.work_token).unwrap();
        }
        observed.lock().unwrap().push(event);
    })
    .unwrap();
    assert!(owner.set(state.clone()).is_ok());
    state.enqueue(prompt("P")).unwrap();
    assert!(matches!(
        &events.lock().unwrap()[..],
        [Notice::Ready(_), Notice::Status(_)]
    ));
}
