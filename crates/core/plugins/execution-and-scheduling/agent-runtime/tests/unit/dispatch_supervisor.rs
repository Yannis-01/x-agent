use super::*;
use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};

#[derive(Clone)]
struct Turn(SessionId, TurnId);

impl DispatchTurn for Turn {
    fn session(&self) -> &SessionId {
        &self.0
    }
    fn id(&self) -> &TurnId {
        &self.1
    }
    fn version(&self) -> i64 {
        1
    }
    fn running(&self) -> bool {
        true
    }
    fn waiting_approval(&self) -> bool {
        false
    }
}

struct Pending(Arc<AtomicBool>);

impl Drop for Pending {
    fn drop(&mut self) {
        self.0.store(true, Ordering::SeqCst);
    }
}

#[test]
fn completion_releases_the_slot_and_applies_the_execution_policy() {
    use DispatchFailure as Failure;
    use DispatchResult as Result;
    let io = || io::Error::other("fixture");
    let cases = [
        ("no turn or completed", Result::Released, None, false, false),
        ("shutdown", Result::Stopping, None, false, false),
        (
            "kernel unavailable",
            Result::Failed(Failure::Unavailable),
            None,
            true,
            false,
        ),
        (
            "pinned route unavailable",
            Result::Failed(Failure::PinnedRouteUnavailable),
            Some(1),
            true,
            false,
        ),
        (
            "already claimed",
            Result::Failed(Failure::Terminal),
            None,
            false,
            false,
        ),
        (
            "checkpoint unavailable on resume",
            Result::Failed(Failure::ApprovalCheckpoint(io())),
            Some(1),
            true,
            true,
        ),
        (
            "checkpoint unavailable on start",
            Result::Failed(Failure::ApprovalCheckpoint(io())),
            None,
            false,
            true,
        ),
        (
            "storage contention on resume",
            Result::Failed(Failure::Storage(io())),
            Some(1),
            true,
            true,
        ),
        (
            "storage contention on start",
            Result::Failed(Failure::Storage(io())),
            None,
            false,
            true,
        ),
        (
            "unexpected runner error",
            Result::Failed(Failure::Other(io())),
            Some(1),
            false,
            true,
        ),
    ];
    let turn = Turn("session".into(), "turn".into());
    for (name, result, approval, retry, report_error) in cases {
        let mut work = DispatchWork::<u8, Pending>::default();
        let blocked = matches!(&result, Result::Failed(_));
        assert_eq!(
            match &result {
                Result::Failed(error) => Some(error.retry(approval.is_some())),
                _ => None,
            },
            blocked.then_some(retry),
            "{name}"
        );
        assert!(work.reserve(&turn.0, &turn.1, 1, true, approval).is_some());
        assert_eq!(
            complete(&mut work, turn.clone(), approval, result).is_some(),
            report_error,
            "{name}"
        );
        assert_eq!(
            work.reserve(&turn.0, &turn.1, 1, true, approval).is_none(),
            blocked,
            "{name}"
        );
        if blocked {
            assert!(
                work.reserve(&turn.0, &turn.1, 2, true, approval).is_some(),
                "{name}"
            );
            work.release(&turn.0);
        }
    }
}

#[test]
fn only_non_durable_approval_handles_are_retained_until_the_wait_ends() {
    let turn = Turn("session".into(), "turn".into());
    for durable in [false, true] {
        let mut work = DispatchWork::<u8, Pending>::default();
        let dropped = Arc::new(AtomicBool::new(false));
        assert!(work.reserve(&turn.0, &turn.1, 1, true, None).is_some());
        assert!(
            complete(
                &mut work,
                turn.clone(),
                None,
                DispatchResult::WaitingApproval {
                    pending: Pending(dropped.clone()),
                    durable,
                }
            )
            .is_none()
        );
        assert_eq!(dropped.load(Ordering::SeqCst), durable);
        assert!(work.reserve(&turn.0, &turn.1, 1, false, None).is_none());
        assert!(work.reserve(&turn.0, &turn.1, 1, false, Some(1)).is_some());
        work.retain_current([(&turn.1, 1, true)]);
        assert_eq!(dropped.load(Ordering::SeqCst), durable);
        work.retain_current([(&turn.1, 2, false)]);
        assert!(dropped.load(Ordering::SeqCst));
    }
}
