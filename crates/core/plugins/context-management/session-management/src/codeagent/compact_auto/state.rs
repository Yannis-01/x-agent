//! compact-auto 的 per-session 跟踪状态与熔断器。

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use agent_runtime_contracts::execution_and_scheduling::RunId;
use context_management_contracts::CancellationToken;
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

/// 一次在途自动压缩：所属的 Run 与随 Run 中止的取消令牌。
#[derive(Clone, Debug)]
struct InFlightCompactionToken {
    run_id: RunId,
    cancellation: CancellationToken,
}

/// 每个会话的自动压缩跟踪状态：轮次、是否已压缩、连续失败次数、在途压缩与已中止的 Run。
#[derive(Clone, Debug, Default)]
pub struct AutoCompactTrackingState {
    pub turn_id: Option<String>,
    pub turn_counter: u32,
    pub compacted: bool,
    /// 本会话已有一次压缩在途：避免同一轮重复 turn.start 触发并发压缩。
    pub compacting: bool,
    pub consecutive_failures: u32,
    /// 在途压缩所属的 Run 与取消令牌；压缩结束时清空。
    in_flight: Option<InFlightCompactionToken>,
    /// 最近一次受理中止的 Run：该 Run 内更晚开始的压缩不再调用压缩引擎。
    aborting_run: Option<RunId>,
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

    /// 开始压缩并登记它的取消令牌；已有在途压缩时返回 `None`，不重复触发。
    ///
    /// 该 Run 已受理中止时，登记的令牌直接处于已取消状态：压缩请求仍进入主流程，
    /// 由主流程在调用引擎前以中止结束。
    pub fn begin_compaction(&mut self, run_id: RunId) -> Option<CancellationToken> {
        if self.compacting {
            return None;
        }
        self.compacting = true;
        let cancellation = CancellationToken::new();
        if self.aborting_run.as_ref() == Some(&run_id) {
            cancellation.cancel();
        }
        self.in_flight = Some(InFlightCompactionToken {
            run_id,
            cancellation: cancellation.clone(),
        });
        Some(cancellation)
    }

    /// 压缩结束（成功、失败或 abort 都必须调用）。
    pub fn end_compaction(&mut self) {
        self.compacting = false;
        self.in_flight = None;
    }

    /// 登记一次被受理中止的 Run，并取消它在途的压缩；返回是否取消了在途压缩。
    ///
    /// 只取消属于该 Run 的在途压缩。`run_id` 为 `None` 时取消本会话任意在途压缩：
    /// 运行时对活动 Run 的中止都带 Run 标识，这里只是保守处理。
    pub fn abort_run(&mut self, run_id: Option<RunId>) -> bool {
        if run_id.is_some() {
            self.aborting_run = run_id.clone();
        }
        let in_flight = self.in_flight.as_ref().filter(|in_flight| {
            run_id
                .as_ref()
                .is_none_or(|run_id| in_flight.run_id == *run_id)
        });
        let cancelled = in_flight.is_some();
        if let Some(in_flight) = in_flight {
            in_flight.cancellation.cancel();
        }
        cancelled
    }

    /// 连续失败达到上限后会话级跳过，只有成功压缩才能复位。
    pub fn breaker_open(&self) -> bool {
        self.consecutive_failures >= MAX_CONSECUTIVE_FAILURES
    }
}
