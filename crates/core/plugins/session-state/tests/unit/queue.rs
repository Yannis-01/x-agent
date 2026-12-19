//! 入队校验、连续领取与令牌失效的回归。
use super::*;
use crate::state::Slot;
use core_contracts::CancellationToken;

/// 模拟运行中的 Runtime 申请当前队首的插队输入。
fn steer(head: &str, key: &str, cancel: &CancellationToken) -> AcquireRequest {
    AcquireRequest {
        target: AcquireTarget::Steer {
            head: head.into(),
            compatibility_key: key.into(),
            cancel: cancel.clone(),
        },
        ..claim(head)
    }
}

/// 无效请求不能污染原有队列、推进版本或发出事件。
#[test]
fn invalid_enqueues_leave_the_queue_unchanged() {
    use StateError::{Forbidden, InvalidInput};
    let (state, events) = observed();
    let sid = SessionId::from("sid");
    state.enqueue(prompt("P")).unwrap();
    let before = state.list(&sid).unwrap();
    events.lock().unwrap().clear();

    let cases = [
        (prompt(" "), InvalidInput),
        (prompt("P"), InvalidInput),
        (
            EnqueueRequest {
                principal: " ".into(),
                ..prompt("P2")
            },
            InvalidInput,
        ),
        (
            EnqueueRequest {
                owner: "compact".into(),
                ..prompt("P2")
            },
            Forbidden,
        ),
        (
            EnqueueRequest {
                source: WorkSource::Internal,
                ..prompt("I")
            },
            InvalidInput,
        ),
        (
            EnqueueRequest {
                kind: WorkKind::Prompt,
                ..command()
            },
            InvalidInput,
        ),
        (
            EnqueueRequest {
                kind: WorkKind::Command(" ".into()),
                ..command()
            },
            InvalidInput,
        ),
        (
            EnqueueRequest {
                owner: " ".into(),
                ..command()
            },
            InvalidInput,
        ),
        (
            EnqueueRequest {
                payload: WorkPayload::Command { intent: " ".into() },
                ..command()
            },
            InvalidInput,
        ),
        (
            EnqueueRequest {
                source: WorkSource::Internal,
                display: None,
                ..command()
            },
            Forbidden,
        ),
        (
            EnqueueRequest {
                payload: WorkPayload::Command {
                    intent: String::new(),
                },
                ..command()
            },
            InvalidInput,
        ),
    ];
    for (req, expected) in cases {
        assert_eq!(state.enqueue(req.clone()), Err(expected), "{req:?}");
        assert_eq!(state.list(&sid).unwrap(), before);
    }
    assert!(events.lock().unwrap().is_empty());
}

/// 命令名与执行插件可以不同；跨命令仍然互斥，只有入队绑定的执行者能领取。
#[test]
fn command_admission_preserves_owner_without_a_business_allowlist() {
    let (state, _) = observed();
    let sid = SessionId::from("sid");
    state
        .enqueue(EnqueueRequest {
            owner: "reporting".into(),
            kind: WorkKind::Command("export".into()),
            id: "E".into(),
            ..command()
        })
        .unwrap();
    assert_eq!(
        state.enqueue(command()),
        Err(StateError::CommandAlreadyQueued)
    );
    let request = |owner: &str| AcquireRequest {
        owner: owner.into(),
        target: AcquireTarget::Command {
            name: "export".into(),
            intent: "digest".into(),
        },
        ..claim("C")
    };
    assert_eq!(
        state.acquire(request("export")).unwrap_err(),
        StateError::NotReady
    );
    let item = state.acquire(request("reporting")).unwrap().pop().unwrap();
    state.consume(&[&item.work_token]).unwrap();
    state.abort(&sid).unwrap();
    assert!(item.cancellation_token.is_cancelled());
    state.release(item.work_token).unwrap();
    state.enqueue(command()).unwrap();
}

/// 审批等待时仍能分批插队；配置不符、过期候选和命令后的输入不得抢占。
#[test]
fn steering_during_approval_preserves_the_prefix_and_run_signal() {
    use SessionStatus::{Busy, RequiresAction};
    let (state, events) = observed();
    let sid = SessionId::from("sid");
    state.enqueue(prompt("P1")).unwrap();
    let first = state.acquire(claim("P1")).unwrap().pop().unwrap();
    state.transition_status(&sid, Busy, RequiresAction).unwrap();
    for req in [prompt("P2"), prompt("P3"), command(), prompt("P4")] {
        state.enqueue(req).unwrap();
    }
    let signal = &first.cancellation_token;
    let before = state.list(&sid).unwrap();
    events.lock().unwrap().clear();
    for (head, key) in [("P1", "model"), ("P2", "other"), ("P3", "model")] {
        assert_eq!(
            state.acquire(steer(head, key, signal)).unwrap_err(),
            StateError::NotReady
        );
        assert_eq!(state.list(&sid).unwrap(), before);
    }
    let batch = state.acquire(steer("P2", "model", signal)).unwrap();
    assert_eq!(
        batch.iter().map(|w| w.id.as_str()).collect::<Vec<_>>(),
        ["P2", "P3"]
    );
    assert_eq!(state.get_status(&sid).unwrap().status, RequiresAction);
    assert_eq!(
        state.acquire(steer("P4", "model", signal)).unwrap_err(),
        StateError::NotReady
    );
    assert_eq!(state.acquire(claim("C")).unwrap_err(), StateError::NotReady);
    assert!(events.lock().unwrap().is_empty());
    state.abort(&sid).unwrap();
    assert!(signal.is_cancelled());
    assert!(batch.iter().all(|w| w.cancellation_token.is_cancelled()));
}

/// 首项已释放时仍以活动 Run 为准，不因领取参数匹配等待项就跨主体或配置插队。
#[test]
fn incompatible_head_waits_for_idle_and_blocks_later_steers() {
    use SessionStatus::{Busy, Idle};
    for (principal, key) in [("other", "model"), ("launcher", "different")] {
        let (state, events) = observed();
        let sid = SessionId::from("sid");
        state.enqueue(prompt("first")).unwrap();
        let first = state.acquire(claim("first")).unwrap().pop().unwrap();
        state.release(first.work_token).unwrap();
        events.lock().unwrap().clear();
        let mut next = prompt("next");
        next.principal = principal.into();
        if let WorkPayload::Prompt { key: value, .. } = &mut next.payload {
            *value = key.into();
        }
        state.enqueue(next).unwrap();
        state.enqueue(prompt("later")).unwrap();
        let mut request = steer("next", key, &first.cancellation_token);
        request.principal = principal.into();
        assert_eq!(state.acquire(request).unwrap_err(), StateError::NotReady);
        assert_eq!(
            state
                .acquire(steer("later", "model", &first.cancellation_token))
                .unwrap_err(),
            StateError::NotReady
        );
        assert!(
            !events
                .lock()
                .unwrap()
                .iter()
                .any(|e| matches!(e, Notice::Ready(_)))
        );
        state.transition_status(&sid, Busy, Idle).unwrap();
        let mut start = claim("next");
        start.principal = principal.into();
        assert_eq!(state.acquire(start).unwrap().len(), 1);
    }
}

/// 已经中断的 Run 不再领取后续插队输入；旧信号也不能传递到下一轮。
#[test]
fn cancelled_run_leaves_late_steer_for_the_next_run() {
    use SessionStatus::{Busy, Idle};
    let (state, _) = observed();
    let sid = SessionId::from("sid");
    state.enqueue(prompt("first")).unwrap();
    let first = state.acquire(claim("first")).unwrap().pop().unwrap();
    state.abort(&sid).unwrap();
    state.enqueue(prompt("next")).unwrap();
    assert_eq!(
        state
            .acquire(steer("next", "model", &first.cancellation_token))
            .unwrap_err(),
        StateError::NotReady
    );
    state.release(first.work_token).unwrap();
    state.transition_status(&sid, Busy, Idle).unwrap();
    let next = state.acquire(claim("next")).unwrap().pop().unwrap();
    first.cancellation_token.cancel();
    assert!(!next.cancellation_token.is_cancelled());
    state.abort(&sid).unwrap();
    assert!(next.cancellation_token.is_cancelled());
}

/// 在 Slot 层借用旧凭证退回，模拟迟到的同会话回调，不为测试复制 WorkToken。
#[test]
fn reacquisition_invalidates_the_previous_generation_for_every_write() {
    let mut slot = Slot::default();
    for id in ["P1", "P2"] {
        slot.works
            .push_back(crate::queue::Work::pending(prompt(id)));
    }
    let mut batch = slot.acquire(claim("P1")).unwrap();
    let old = batch.pop().unwrap();
    let first = batch.pop().unwrap();
    slot.confirm_batch(&[&first.work_token]).unwrap();
    slot.requeue(&old.work_token).unwrap();
    let current = slot
        .acquire(steer("P2", "model", &first.cancellation_token))
        .unwrap()
        .pop()
        .unwrap();
    let before = slot.view(None);
    assert_eq!(
        slot.confirm_batch(&[&old.work_token]),
        Err(StateError::StaleToken)
    );
    assert_eq!(slot.requeue(&old.work_token), Err(StateError::StaleToken));
    assert!(matches!(
        slot.release(&old.work_token),
        Err(StateError::StaleToken)
    ));
    assert_eq!(slot.view(None), before);
    slot.confirm_batch(&[&current.work_token]).unwrap();
    slot.release(&current.work_token).unwrap();
    assert!(matches!(
        slot.release(&current.work_token),
        Err(StateError::StaleToken)
    ));
}

/// 批次后半段重复或属于别的会话时，前半段也不能部分提交。
#[test]
fn invalid_batches_leave_both_sessions_consumable() {
    let (state, events) = observed();
    let sid = SessionId::from("sid");
    let other = SessionId::from("other");
    state.enqueue(prompt("P1")).unwrap();
    state.enqueue(prompt("P2")).unwrap();
    state
        .enqueue(EnqueueRequest {
            session_id: other.clone(),
            ..prompt("P2")
        })
        .unwrap();
    let batch = state.acquire(claim("P1")).unwrap();
    let foreign = state
        .acquire(AcquireRequest {
            session_id: other.clone(),
            ..claim("P2")
        })
        .unwrap();
    let a = &batch[0].work_token;
    let b = &batch[1].work_token;
    let c = &foreign[0].work_token;
    let before = (state.list(&sid).unwrap(), state.list(&other).unwrap());
    events.lock().unwrap().clear();
    for tokens in [&[][..], &[a, a], &[a, c], &[b, a]] {
        assert_eq!(state.consume(tokens), Err(StateError::InvalidBatch));
    }
    assert_eq!(
        (state.list(&sid).unwrap(), state.list(&other).unwrap()),
        before
    );
    assert!(events.lock().unwrap().is_empty());
    state.consume(&[a, b]).unwrap();
    state.consume(&[c]).unwrap();
}
