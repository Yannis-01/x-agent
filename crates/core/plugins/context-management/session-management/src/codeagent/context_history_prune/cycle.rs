//! 裁剪周期的 per-session 粘性状态。
//!
//! 档位在本周期内只置位一次，已置位档位的投影对后续请求保持粘性；压缩完成、会话重置或会话
//! 关闭后无条件重置。布尔赋值天然幂等，重置没有修订比较，也不做防重发。

use std::collections::HashMap;
use std::sync::{Mutex, MutexGuard};

use context_management_contracts::context::context_history_prune::{CycleState, HistoryPruneStage};
use core_contracts::SessionId;

/// 全部会话的裁剪周期状态。
#[derive(Debug, Default)]
pub struct SessionCycleStates {
    states: Mutex<HashMap<SessionId, CycleState>>,
}

impl SessionCycleStates {
    /// 空状态。
    pub fn new() -> Self {
        Self::default()
    }

    fn states(&self) -> MutexGuard<'_, HashMap<SessionId, CycleState>> {
        // 锁中毒只发生在其他线程 panic 时：状态本身是纯布尔标记，继续使用不会破坏不变量。
        self.states
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// 读取会话当前的周期状态；未登记时为默认值。
    pub fn state(&self, session_id: &SessionId) -> CycleState {
        self.states().get(session_id).copied().unwrap_or_default()
    }

    /// 按决策档位置位：只有实际裁到内容（`didPrune`）时才调用，`None` 不置位。
    pub fn mark_applied(&self, session_id: &SessionId, stage: HistoryPruneStage) {
        if stage == HistoryPruneStage::None {
            return;
        }
        let mut states = self.states();
        states
            .entry(session_id.clone())
            .or_default()
            .mark_applied(stage);
    }

    /// 无条件重置会话状态，返回重置前的状态供遥测关联。
    pub fn reset(&self, session_id: &SessionId) -> CycleState {
        let mut states = self.states();
        match states.get_mut(session_id) {
            Some(state) => {
                let before = *state;
                *state = CycleState::default();
                before
            }
            None => CycleState::default(),
        }
    }

    /// 会话关闭：丢弃该会话的状态（`HashMap` 里不再保留任何标记）。
    pub fn forget(&self, session_id: &SessionId) -> bool {
        self.states().remove(session_id).is_some()
    }

    /// 当前跟踪的会话数（诊断与单测断言用）。
    pub fn tracked(&self) -> usize {
        self.states().len()
    }
}
