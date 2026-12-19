//! 状态机、命令授权与取消的边界。
use super::*;
use SessionStatus::{Busy, Idle, RequiresAction};

/// 状态迁移必须匹配当前状态；未释放的输入即使已消费也阻止回到 Idle。
#[test]
fn only_legal_transitions_emit_status_changes() {
    let (state, events) = observed();
    let sid = SessionId::from("sid");
    let reject = |from, to| {
        let before = state.list(&sid).unwrap();
        let status = state.get_status(&sid).unwrap();
        let count = events.lock().unwrap().len();
        assert_eq!(
            state.transition_status(&sid, from, to),
            Err(StateError::InvalidTransition)
        );
        assert_eq!(state.list(&sid).unwrap(), before);
        assert_eq!(state.get_status(&sid).unwrap(), status);
        assert_eq!(events.lock().unwrap().len(), count);
    };
    for to in [Idle, Busy, RequiresAction] {
        reject(Idle, to);
    }
    state.enqueue(prompt("P")).unwrap();
    let work = state.acquire(claim("P")).unwrap().pop().unwrap();
    state.consume(&[&work.work_token]).unwrap();
    reject(Busy, Busy);
    reject(Busy, Idle);
    reject(RequiresAction, Busy);
    state.transition_status(&sid, Busy, RequiresAction).unwrap();
    reject(RequiresAction, RequiresAction);
    reject(RequiresAction, Idle);
    reject(Busy, RequiresAction);
    state.transition_status(&sid, RequiresAction, Busy).unwrap();
    state.release(work.work_token).unwrap();
    assert_eq!(state.get_status(&sid).unwrap().status, Busy);
    state.transition_status(&sid, Busy, Idle).unwrap();
    let changes = events
        .lock()
        .unwrap()
        .iter()
        .filter_map(|event| match event {
            Notice::Status(change) => {
                Some((change.session_id.clone(), change.previous, change.current))
            }
            _ => None,
        })
        .collect::<Vec<_>>();
    assert_eq!(
        changes,
        [
            (sid.clone(), Idle, Busy),
            (sid.clone(), Busy, RequiresAction),
            (sid.clone(), RequiresAction, Busy),
            (sid, Busy, Idle),
        ]
    );
}

/// 审批中结束运行：未消费的输入只移除展示，回到 Idle 才能唤醒命令。
#[test]
fn rejected_prompt_blocks_compact_until_approval_run_exits() {
    let (state, events) = observed();
    let sid = SessionId::from("sid");
    state.enqueue(prompt("P")).unwrap();
    let work = state.acquire(claim("P")).unwrap().pop().unwrap();
    state.transition_status(&sid, Busy, RequiresAction).unwrap();
    state.enqueue(command()).unwrap();
    state.enqueue(prompt("next")).unwrap();
    events.lock().unwrap().clear();
    state.release(work.work_token).unwrap();
    assert_eq!(state.acquire(claim("C")).unwrap_err(), StateError::NotReady);
    assert_eq!(state.list(&sid).unwrap().ready_command, None);
    state.transition_status(&sid, RequiresAction, Idle).unwrap();
    assert!(matches!(&events.lock().unwrap()[..],
        [Notice::Snapshot(wait), Notice::Consumed(wake), Notice::Snapshot(after), Notice::Status(status), Notice::Ready(ready)]
        if wait.queue.iter().map(|item| item.submission_id.as_str()).collect::<Vec<_>>() == ["C", "next"]
        && wake.items.len() == 1 && wake.items[0].submission_id == "C"
        && after.queue.len() == 1 && after.queue[0].submission_id == "next"
        && (status.previous, status.current) == (RequiresAction, Idle)
        && ready.head == "C"
    ));
}

/// 命令身份、所有者、名称与摘要均须复核；拒绝时就绪记录不能被消耗。
#[test]
fn mismatched_command_claims_preserve_the_ready_attempt() {
    let (state, events) = observed();
    let sid = SessionId::from("sid");
    state.enqueue(command()).unwrap();
    let before = state.list(&sid).unwrap();
    events.lock().unwrap().clear();
    let attempt = |name: &str, intent: &str| AcquireRequest {
        target: AcquireTarget::Command {
            name: name.into(),
            intent: intent.into(),
        },
        ..claim("C")
    };
    let cases = [
        (
            AcquireRequest {
                principal: "other".into(),
                ..claim("C")
            },
            StateError::Forbidden,
        ),
        (
            AcquireRequest {
                owner: "agent_runtime".into(),
                ..claim("C")
            },
            StateError::NotReady,
        ),
        (attempt("other", "digest"), StateError::NotReady),
        (attempt("compact", "other"), StateError::NotReady),
        (claim("P"), StateError::NotReady),
    ];
    for (req, error) in cases {
        assert_eq!(state.acquire(req).unwrap_err(), error);
        assert_eq!(state.list(&sid).unwrap(), before);
    }
    assert!(events.lock().unwrap().is_empty());
    assert_eq!(state.acquire(claim("C")).unwrap()[0].id, "C");
}

/// 无目标、越权和重复 Abort 分别核对本次调用命中标志，不得提前释放或发事件。
#[tokio::test]
async fn abort_only_matches_the_authorized_running_command() {
    let (state, events) = observed();
    let sid = SessionId::from("sid");
    let abort = |principal| with_command_abort(principal, async { state.abort(&sid) });
    assert_eq!(abort("launcher").await, (Ok(()), false));
    state.enqueue(command()).unwrap();
    state.enqueue(prompt("P")).unwrap();
    events.lock().unwrap().clear();
    assert_eq!(abort("launcher").await, (Ok(()), false));
    let work = state.acquire(claim("C")).unwrap().pop().unwrap();
    let before = state.list(&sid).unwrap();
    assert_eq!(state.get_status(&sid).unwrap().status, Idle);
    assert_eq!(abort("other").await, (Err(StateError::Forbidden), false));
    assert!(!work.cancellation_token.is_cancelled());
    for _ in 0..2 {
        assert_eq!(abort("launcher").await, (Ok(()), true));
        assert!(work.cancellation_token.is_cancelled());
        assert_eq!(state.acquire(claim("P")).unwrap_err(), StateError::NotReady);
        assert_eq!(state.list(&sid).unwrap(), before);
    }
    assert!(events.lock().unwrap().is_empty());
    state.release(work.work_token).unwrap();
    assert_eq!(abort("launcher").await, (Ok(()), false));
    assert!(matches!(&events.lock().unwrap()[..], [Notice::Ready(r)] if r.head == "P"));
}
