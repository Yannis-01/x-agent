//! 响应式压缩的每会话状态：防循环标记与进行中标记。

use std::collections::HashMap;

use core_contracts::SessionId;

/// 每个会话的响应式压缩状态。
///
/// 「最近一次成功响应式压缩所在的轮次」保证同一轮内不重复压缩；进行中标记保证同一会话
/// 在压缩返回前不重复触发。两者只在成功时写入，失败与中止都不占用本轮的触发资格。
#[derive(Clone, Debug, Default)]
pub(crate) struct ReactiveState {
    /// 最近一次成功响应式压缩所在的轮次标识。
    compacted_turn: Option<String>,
    /// 该会话有一次响应式压缩尚未返回。
    compacting: bool,
}

impl ReactiveState {
    /// 续推询问到达时的触发判定：本轮已成功压缩过，或已有压缩在进行中时不再触发。
    ///
    /// 轮次不同于已记录的轮次时视为新轮次：清空旧记录后允许触发。
    pub(crate) fn should_trigger(&mut self, turn_id: &str) -> bool {
        match self.compacted_turn.as_deref() {
            Some(compacted) if compacted == turn_id => return false,
            Some(_) => self.compacted_turn = None,
            None => {}
        }
        !self.compacting
    }

    /// 开始压缩：置进行中标记。调用方已通过 [`Self::should_trigger`] 判定可以触发。
    pub(crate) fn begin(&mut self) {
        self.compacting = true;
    }

    /// 压缩成功：记录轮次标识并清除进行中标记。
    pub(crate) fn record_success(&mut self, turn_id: &str) {
        self.compacted_turn = Some(turn_id.to_owned());
        self.compacting = false;
    }

    /// 压缩失败或中止：只清除进行中标记，不占用本轮的触发资格。
    pub(crate) fn record_failure(&mut self) {
        self.compacting = false;
    }
}

/// 以 `SessionId` 键控的响应式压缩状态表。
#[derive(Clone, Debug, Default)]
pub(crate) struct ReactiveSessions {
    sessions: HashMap<SessionId, ReactiveState>,
}

impl ReactiveSessions {
    /// 续推询问到达时的触发判定；可以触发时置进行中标记并返回 `true`。
    pub(crate) fn begin(&mut self, session_id: &SessionId, turn_id: &str) -> bool {
        let state = self.sessions.entry(session_id.clone()).or_default();
        if !state.should_trigger(turn_id) {
            return false;
        }
        state.begin();
        true
    }

    /// 压缩返回后更新状态：成功记录轮次，失败与中止只清除进行中标记。
    ///
    /// 会话状态已被清理时不再重建，避免在途压缩把已清理的会话复活。
    pub(crate) fn finish(&mut self, session_id: &SessionId, turn_id: &str, succeeded: bool) {
        let Some(state) = self.sessions.get_mut(session_id) else {
            return;
        };
        if succeeded {
            state.record_success(turn_id);
        } else {
            state.record_failure();
        }
    }

    /// 删除该会话的状态；会话已无记录时不做任何事。
    pub(crate) fn remove(&mut self, session_id: &SessionId) {
        self.sessions.remove(session_id);
    }
}

#[cfg(test)]
#[path = "../../../tests/unit/codeagent/compact_reactive/state.rs"]
mod tests;
