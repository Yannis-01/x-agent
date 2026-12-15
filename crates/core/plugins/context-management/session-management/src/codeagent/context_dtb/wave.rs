//! wave batching：把并行到达的工具调用归并成一次轮次。
//!
//! 轮次结束事件给出本轮的工具调用标识（`Vec<String>`），每个调用映射成
//! `tool:{call_id}` 形态：并行调用的 ID 各异，无法按 ID 去重，改用 [`WAVE_GAP_MS`] 时间窗——
//! 窗口内到达的调用直接跳过计数，窗口外的第一条调用开启新波次并以 `wave:{now_ms}` 作为记账 ID。
//!
//! `assistant:` 前缀形态保留给按响应去重的调用方：它的记账会清除时间窗状态，因此「一次响应里
//! 多个工具调用」与「两条相邻响应里的裸工具调用」不会互相污染。

use std::collections::HashMap;
use std::sync::Mutex;

/// 并行工具调用的归并窗口（毫秒）：同一窗口内到达的 `tool:` 计数 ID 计为一次波次。
pub const WAVE_GAP_MS: u64 = 2_000_u64;

/// 工具调用的计数 ID。
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ResponseId {
    /// `assistant:<response_id>`：按 API 响应去重。
    Assistant(String),
    /// `tool:<tool_use_id>`：并行调用 ID 各异，需要时间窗归并。
    Tool(String),
}

impl ResponseId {
    /// 记账 ID（`assistant:{id}` / `tool:{tool_use_id}`）。
    pub fn idempotency_key(&self) -> String {
        match self {
            Self::Assistant(response_id) => format!("assistant:{response_id}"),
            Self::Tool(tool_use_id) => format!("tool:{tool_use_id}"),
        }
    }
}

/// 单个对话的波次归并状态。
#[derive(Clone, Debug, Default)]
pub struct WaveBatch {
    /// 本次波次首条工具调用的到达时刻（毫秒）；`None` 表示没有进行中的波次。
    last_tool_at_ms: Option<u64>,
    /// 最近一次记账 ID（去重同一响应的重复调用）。
    last_counted_id: Option<String>,
}

impl WaveBatch {
    /// 新建空状态。
    pub fn new() -> Self {
        Self::default()
    }

    /// 清空窗口状态（`UserPromptSubmit` / `SubagentStart` 的 `lastToolTime.delete`）。
    pub fn clear(&mut self) {
        self.last_tool_at_ms = None;
        self.last_counted_id = None;
    }

    /// 观察一条工具调用，返回 `Some(记账 ID)` 表示计入一轮，`None` 表示被去重跳过。
    pub fn observe(&mut self, response_id: ResponseId, now_ms: u64) -> Option<String> {
        match response_id {
            ResponseId::Assistant(response_id) => {
                // assistant 前缀天然去重，并清除 wave 状态：下一条裸工具调用一定开启新波次。
                self.last_tool_at_ms = None;
                let key = ResponseId::Assistant(response_id).idempotency_key();
                if self.last_counted_id.as_deref() == Some(key.as_str()) {
                    return None;
                }
                self.last_counted_id = Some(key.clone());
                Some(key)
            }
            ResponseId::Tool(_tool_use_id) => {
                if let Some(last) = self.last_tool_at_ms {
                    // 时间窗内到达：并行工具调用计为同一波次，跳过计数（窗口锚在波次首条）。
                    if now_ms.saturating_sub(last) < WAVE_GAP_MS {
                        return None;
                    }
                }
                self.last_tool_at_ms = Some(now_ms);
                let key = format!("wave:{now_ms}");
                self.last_counted_id = Some(key.clone());
                Some(key)
            }
        }
    }
}

/// 按 conversationId 隔离的波次归并状态表。
#[derive(Debug, Default)]
pub struct WaveTracker {
    /// 每个对话一份波次状态。
    states: Mutex<HashMap<String, WaveBatch>>,
}

impl WaveTracker {
    /// 建一张空状态表。
    pub fn new() -> Self {
        Self::default()
    }

    /// 读-改-写一个对话的波次状态。
    pub fn with_state<R>(
        &self,
        conversation_id: &str,
        update: impl FnOnce(&mut WaveBatch) -> R,
    ) -> R {
        let mut states = self
            .states
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        update(states.entry(conversation_id.to_owned()).or_default())
    }

    /// 会话结束：丢弃该会话的波次状态。
    pub fn forget(&self, conversation_id: &str) {
        let mut states = self
            .states
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        states.remove(conversation_id);
    }
}

#[cfg(test)]
#[path = "../../../tests/unit/codeagent/context_dtb/wave.rs"]
mod tests;
