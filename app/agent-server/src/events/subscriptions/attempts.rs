//! 已观察到的持久状态给每个 Turn 设置实时输出的最低执行版本。

use super::{EventView, transient};
use serde::Deserialize;
use std::collections::VecDeque;

#[derive(Default)]
pub(super) struct AttemptBoundaries(VecDeque<(String, i64)>);

impl AttemptBoundaries {
    pub(super) fn observe(&mut self, event: &EventView) {
        if !event.event_type.starts_with("Turn") {
            return;
        }
        #[derive(Deserialize)]
        struct State<'a> {
            state: &'a str,
            state_version: i64,
        }
        let Some((turn, payload)) = event.turn_id.as_ref().zip(event.payload_json.as_deref())
        else {
            return;
        };
        let Ok(state) = serde_json::from_str::<State<'_>>(payload) else {
            return;
        };
        let minimum = match state.state {
            "Running" => state.state_version,
            "WaitingApproval" | "Paused" | "Suspended" | "Reconcile" | "Completed" | "Failed"
            | "Cancelled" | "RecoveryError" => state.state_version.saturating_add(1),
            _ => return,
        };
        // 恢复会提高同一 Turn 的执行版本。保留最低版本，旧租约的缓冲不能在恢复后复活。
        let minimum = self
            .0
            .iter()
            .position(|(id, _)| id == turn)
            .and_then(|index| self.0.remove(index))
            .map_or(minimum, |(_, previous)| previous.max(minimum));
        if self.0.len() == transient::CAPACITY {
            self.0.pop_front();
        }
        self.0.push_back((turn.clone(), minimum));
    }

    pub(super) fn accepts(&self, frame: &transient::Frame) -> bool {
        self.0
            .iter()
            .find(|(turn, _)| turn == frame.turn_id())
            .map_or_else(
                // 已排出的状态不能让缓冲中的旧信号再次进入输出。
                || frame.attempt_open(),
                |(_, minimum)| frame.turn_version() >= *minimum,
            )
    }
}
