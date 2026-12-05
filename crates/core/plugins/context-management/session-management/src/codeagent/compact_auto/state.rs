//! compact-auto 的 per-session 跟踪状态与熔断器。

use super::config::MAX_CONSECUTIVE_FAILURES;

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
