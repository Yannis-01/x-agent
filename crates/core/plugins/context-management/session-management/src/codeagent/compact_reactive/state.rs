//! 响应式压缩的每会话状态：一次失败序列内的超限次数与进行中标记。

use std::collections::HashMap;
use std::sync::{Mutex, MutexGuard};

use core_contracts::SessionId;

/// 每个会话的响应式压缩状态。
///
/// 「失败序列」是两次成功模型请求之间连续超限的一段。序列内记录超限被处理的次数，
/// 日志据此标注「第几次超限」。
#[derive(Clone, Debug, Default)]
pub(crate) struct ReactiveState {
    /// 当前失败序列所属的运行；运行变化即开始新的序列。
    streak_run: Option<String>,
    /// 本序列内已经处理过的超限次数。
    attempts: u32,
    /// 该会话有一次续推处理尚未返回。
    busy: bool,
}

impl ReactiveState {
    /// 结束当前失败序列并开始新的一个：记录它所属的运行，`None` 表示等待下一次运行。
    fn restart(&mut self, run_id: Option<&str>) {
        self.streak_run = run_id.map(str::to_owned);
        self.attempts = 0_u32;
    }
}

/// 以 `SessionId` 键控的响应式压缩状态表。
#[derive(Clone, Debug, Default)]
pub(crate) struct ReactiveSessions {
    sessions: HashMap<SessionId, ReactiveState>,
}

/// 一次续推处理的持有凭证：存活期间该会话保持「处理中」，丢弃时自动清除。
pub(crate) struct Step<'a> {
    sessions: &'a Mutex<ReactiveSessions>,
    session_id: SessionId,
}

fn lock(sessions: &Mutex<ReactiveSessions>) -> MutexGuard<'_, ReactiveSessions> {
    sessions
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

impl Step<'_> {
    /// 本次处理是本失败序列里的第几次超限，从 1 开始。
    pub(crate) fn attempt(&self) -> u32 {
        let sessions = lock(self.sessions);
        sessions
            .sessions
            .get(&self.session_id)
            .map(|state| state.attempts)
            .unwrap_or(0_u32)
    }
}

impl Drop for Step<'_> {
    fn drop(&mut self) {
        let mut sessions = lock(self.sessions);
        if let Some(state) = sessions.sessions.get_mut(&self.session_id) {
            state.busy = false;
        }
    }
}

impl ReactiveSessions {
    /// 模型请求成功完成：结束该会话的失败序列，之后的超限重新开始计数。
    pub(crate) fn record_progress(&mut self, session_id: &SessionId) {
        if let Some(state) = self.sessions.get_mut(session_id) {
            state.restart(None);
        }
    }

    /// 删除该会话的状态；会话已无记录时不做任何事。
    pub(crate) fn remove(&mut self, session_id: &SessionId) {
        self.sessions.remove(session_id);
    }
}

/// 开始一次续推处理；该会话已有处理在进行时返回 `None`。
///
/// 运行标识与当前失败序列不同时开始新的序列。返回的凭证在存活期间阻止同一会话再次
/// 进入，丢弃时自动解除。
pub(crate) fn begin_step<'a>(
    sessions: &'a Mutex<ReactiveSessions>,
    session_id: &SessionId,
    run_id: &str,
) -> Option<Step<'a>> {
    let mut guard = lock(sessions);
    let state = guard.sessions.entry(session_id.clone()).or_default();
    if state.busy {
        return None;
    }
    if state.streak_run.as_deref() != Some(run_id) {
        state.restart(Some(run_id));
    }
    state.busy = true;
    state.attempts = state.attempts.saturating_add(1_u32);
    Some(Step {
        sessions,
        session_id: session_id.clone(),
    })
}

#[cfg(test)]
#[path = "../../../tests/unit/codeagent/compact_reactive/state.rs"]
mod tests;
