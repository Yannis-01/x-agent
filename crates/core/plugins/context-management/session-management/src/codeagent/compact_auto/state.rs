//! compact-auto 的 per-session 跟踪状态与熔断器。

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use core_contracts::SessionId;

use super::config::MAX_CONSECUTIVE_FAILURES;

/// 自动压缩在途标记的守卫：无论压缩流程正常结束还是 future 被丢弃，作用域结束时都复位在途标记。
///
/// 压缩流程被丢弃（运行取消使生命周期回调中断）时不会走到登记结果的那一步，没有守卫的话
/// 在途标记会一直保留，同一会话之后的自动压缩都会被 [`AutoCompactTrackingState::begin_compaction`] 拒绝。
pub struct InFlightCompaction {
    sessions: Arc<Mutex<HashMap<SessionId, AutoCompactTrackingState>>>,
    session_id: SessionId,
}

impl InFlightCompaction {
    /// 登记一次在途压缩；会话状态由调用方先行置为在途。
    pub fn new(
        sessions: Arc<Mutex<HashMap<SessionId, AutoCompactTrackingState>>>,
        session_id: SessionId,
    ) -> Self {
        Self {
            sessions,
            session_id,
        }
    }
}

impl Drop for InFlightCompaction {
    fn drop(&mut self) {
        let mut sessions = self
            .sessions
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        // 会话已关闭时不再重建状态，避免在途压缩把已清理的会话复活。
        if let Some(state) = sessions.get_mut(&self.session_id) {
            state.end_compaction();
        }
    }
}

/// 每个会话的自动压缩跟踪状态：轮次、是否已压缩、连续失败次数。
#[derive(Clone, Debug, Default)]
pub struct AutoCompactTrackingState {
    pub turn_id: Option<String>,
    pub turn_counter: u32,
    pub compacted: bool,
    /// 本会话已有一次压缩在途：避免同一轮重复 turn.start 触发并发压缩。
    pub compacting: bool,
    pub consecutive_failures: u32,
}

impl AutoCompactTrackingState {
    /// 新轮次到达：轮次号变化时重置本轮 `compacted`，同轮重复事件保持。
    pub fn on_turn_start(&mut self, turn_id: &str) {
        if self.turn_id.as_deref() != Some(turn_id) {
            self.turn_id = Some(turn_id.to_owned());
            self.turn_counter = self.turn_counter.saturating_add(1);
            self.compacted = false;
        }
    }

    /// 压缩成功：复位熔断计数并标记本会话已压缩。
    pub fn record_success(&mut self) {
        self.compacted = true;
        self.consecutive_failures = 0;
    }

    /// 非 abort 失败：累加连续失败次数。
    pub fn record_failure(&mut self) {
        self.consecutive_failures = self.consecutive_failures.saturating_add(1);
    }

    /// 开始压缩；已有在途压缩时返回 `false`，不重复触发。
    pub fn begin_compaction(&mut self) -> bool {
        if self.compacting {
            return false;
        }
        self.compacting = true;
        true
    }

    /// 压缩结束（成功、失败或 abort 都必须调用）。
    pub fn end_compaction(&mut self) {
        self.compacting = false;
    }

    /// 连续失败达到上限后会话级跳过，只有成功压缩才能复位。
    pub fn breaker_open(&self) -> bool {
        self.consecutive_failures >= MAX_CONSECUTIVE_FAILURES
    }
}
