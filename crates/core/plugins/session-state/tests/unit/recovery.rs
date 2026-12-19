//! 持久化失败和退出安全性。
use super::*;

#[derive(Default)]
struct Journal {
    /// 存在的命令标记。
    pending: Mutex<Option<String>>,
    /// 注入退出失败。
    fail_finish: bool,
}

impl QueueRecoveryApi for Journal {
    /// 返回先前进程的隔离会话。
    fn blocked_sessions(&self) -> StateResult<Vec<SessionId>> {
        Ok(vec![SessionId::from("unknown")])
    }
    /// 登记已有命令时绝不覆盖旧标记。
    fn register_command(&self, _: &SessionId, id: &str, _: &str) -> StateResult<()> {
        let mut pending = self.pending.lock().unwrap();
        if pending.is_some() {
            return Err(StateError::CommandAlreadyQueued);
        }
        *pending = Some(id.to_owned());
        Ok(())
    }
    /// 开始执行由命令执行者登记。
    fn start_command(&self, _: &SessionId, _: &str, _: &str) -> StateResult<()> {
        unreachable!()
    }
    /// 仅清理已登记的同一标识。
    fn finish_command(&self, _: &SessionId, id: &str) -> StateResult<()> {
        if self.fail_finish {
            return Err(StateError::Unavailable);
        }
        assert_eq!(self.pending.lock().unwrap().take().as_deref(), Some(id));
        Ok(())
    }
}

/// 未知顺序和无法清理的旧标记都阻止后继输入。
#[test]
fn unresolved_command_freezes_only_the_affected_session() {
    let journal = Arc::new(Journal {
        fail_finish: true,
        ..Default::default()
    });
    let state = Store::new(Some(journal), |_| {}).unwrap();
    assert_eq!(
        state.enqueue(EnqueueRequest {
            session_id: SessionId::from("unknown"),
            ..prompt("old")
        }),
        Err(StateError::Unavailable)
    );
    state.enqueue(command()).unwrap();
    state.enqueue(prompt("P")).unwrap();
    let work = state.acquire(claim("C")).unwrap().pop().unwrap();
    state.release(work.work_token).unwrap();
    assert_eq!(
        state.acquire(claim("P")).unwrap_err(),
        StateError::Unavailable
    );
    state
        .enqueue(EnqueueRequest {
            session_id: SessionId::from("other"),
            ..prompt("ok")
        })
        .unwrap();
}

/// 登记冲突不清除先前标记，关闭时只移除本次成功受理的等待命令。
#[test]
fn failed_registration_never_clears_a_previous_marker() {
    let journal = Arc::new(Journal::default());
    let state = Store::new(Some(journal.clone()), |_| {}).unwrap();
    let sid = SessionId::from("sid");
    journal.register_command(&sid, "C", "digest").unwrap();
    assert_eq!(
        state.enqueue(command()),
        Err(StateError::CommandAlreadyQueued)
    );
    assert_eq!(journal.pending.lock().unwrap().take().as_deref(), Some("C"));
    state.enqueue(command()).unwrap();
    state.close(&sid).unwrap();
    assert!(journal.pending.lock().unwrap().is_none());
    assert_eq!(state.enqueue(prompt("P")), Err(StateError::Closing));
    state.reopen(&sid).unwrap();
    state.enqueue(prompt("P")).unwrap();
}

/// 退役请求中止以后仍允许已领取命令确认安全退出。
#[test]
fn shutdown_cancels_without_forgetting_the_running_command() {
    let journal = Arc::new(Journal::default());
    let state = Store::new(Some(journal.clone()), |_| {}).unwrap();
    state.enqueue(command()).unwrap();
    let work = state.acquire(claim("C")).unwrap().pop().unwrap();
    state.retire().unwrap();
    assert!(work.cancellation_token.is_cancelled());
    assert_eq!(journal.pending.lock().unwrap().as_deref(), Some("C"));
    assert_eq!(state.enqueue(prompt("P")), Err(StateError::Closing));
    state.release(work.work_token).unwrap();
    assert!(journal.pending.lock().unwrap().is_none());
}
