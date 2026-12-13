//! 三个事件入口：会话创建、用户输入、工具循环轮结束（设计里的 PostToolUse 事件点）。
//!
//! 接线以用户裁决为准：`session/created`、`loop-lifecycle` 的 `BeforeLoopStart`（用户输入）与
//! `AfterTurnEnd`（工具循环轮结束），不订阅 hook-management 事件。计数每次用户请求重置，所以
//! 恢复会话不需要从 transcript 重建计数；`session/state-restored` 只用于清掉同进程里的陈旧状态。

use context_management_contracts::SessionId;
use context_management_contracts::context::context_dtb::{ConversationTurnState, DtbTelemetry};

use super::guidance::{
    format_checkpoint_guidance, format_initial_guidance, format_session_start_guidance,
    format_subagent_start_guidance,
};
use super::tracker::{current_budget, record_response_turn};
use super::wave::ResponseId;
use super::{ContextDtb, LOG_TARGET};

impl ContextDtb {
    /// `session/created`：会话创建后注入启动指引；子代理会话合并注入。
    ///
    /// # 参数
    /// - `session_id`：新建的会话。
    /// - `agent_id`：创建参数里的 `agentId`；有值表示子代理会话。
    ///
    /// # 返回值
    /// 需要注入的 guidance；不需要注入时为 `None`。
    pub fn on_session_created(
        &self,
        session_id: &SessionId,
        agent_id: Option<&str>,
    ) -> Option<String> {
        if !self.enabled() {
            return None;
        }
        let conversation_id = session_id.as_str();
        self.remember_subagent(conversation_id, agent_id.is_some());
        let guidance = if agent_id.is_some() {
            // 子代理会话：等价 SessionStart + UserPromptSubmit 的合并注入。
            self.reset_turn_window(conversation_id);
            Some(format_subagent_start_guidance(&self.config))
        } else {
            Some(format_session_start_guidance(&self.config))
        };
        let state = self.tracker.with_state(conversation_id, |state| *state);
        self.emit(DtbTelemetry::session_start(
            conversation_id.to_owned(),
            state.tool_turns,
            state.conversation_turns,
            current_budget(&state, &self.config),
        ));
        guidance
    }

    /// `session/state-restored`：恢复会话前清掉同进程里的陈旧状态（计数与波次都从零开始）。
    ///
    /// 指引不在这里注入：恢复会话的原始 SessionStart 已经注入过，且计数每次用户请求清零。
    pub fn on_session_restored(&self, session_id: &SessionId) {
        self.forget_session(session_id);
    }

    /// 用户输入：重置工具窗口、`conversation_turns += 1`、清波次状态，注入完整初始策略。
    pub fn on_user_input(&self, session_id: &SessionId) -> Option<String> {
        if !self.enabled() {
            return None;
        }
        let conversation_id = session_id.as_str();
        self.reset_turn_window(conversation_id);
        Some(format_initial_guidance(&self.config))
    }

    /// 工具循环轮结束（设计里的 PostToolUse 事件点）：wave batching 计数后按阈值表产出提醒。
    ///
    /// 使用系统时钟；需要确定时间窗的测试走 [`Self::on_turn_end_at`]。
    ///
    /// # 参数
    /// - `session_id`：本轮所属会话。
    /// - `tool_calls`：本轮的模型工具调用标识（按顺序）。
    pub fn on_turn_end(&self, session_id: &SessionId, tool_calls: &[String]) -> Option<String> {
        self.on_turn_end_at(session_id, tool_calls, super::events::now_ms())
    }

    /// 带显式到达时刻（毫秒）的轮次结束处理。
    pub fn on_turn_end_at(
        &self,
        session_id: &SessionId,
        tool_calls: &[String],
        now: u64,
    ) -> Option<String> {
        if !self.enabled() || tool_calls.is_empty() {
            return None;
        }
        let conversation_id = session_id.as_str();
        // 同一轮内的并行调用合并为一次波次：只有首条调用会开启新波次。
        let counted = tool_calls.iter().any(|call_id| {
            self.waves
                .with_state(conversation_id, |wave| {
                    wave.observe(ResponseId::Tool(call_id.clone()), now)
                })
                .is_some()
        });
        if !counted {
            return None;
        }
        let (state, phase) = self.tracker.with_state(conversation_id, |state| {
            let phase = record_response_turn(state, &self.config);
            (*state, phase)
        });
        let phase = phase?;
        if phase.logs_telemetry() {
            self.emit(DtbTelemetry::checkpoint(
                conversation_id.to_owned(),
                state.tool_turns,
                state.conversation_turns,
                phase,
            ));
        }
        if self.is_subagent(conversation_id) {
            // 子代理只计数，不注入预算提醒。
            return None;
        }
        tracing::debug!(
            target: LOG_TARGET,
            phase = phase.telemetry_phase(),
            "dtb_checkpoint_reached"
        );
        Some(format_checkpoint_guidance(phase, &state, &self.config))
    }

    /// 重置一个会话的工具窗口与波次状态：`UserPromptSubmit` / 子代理启动时调用。
    pub(super) fn reset_turn_window(&self, conversation_id: &str) {
        self.tracker.with_state(conversation_id, |state| {
            *state = ConversationTurnState {
                tool_turns: 0_u32,
                conversation_turns: state.conversation_turns.saturating_add(1_u32),
                last_reminder_phase: 0_u32,
            };
        });
        self.waves.forget(conversation_id);
    }
}

/// 系统时钟毫秒。
pub(super) fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0_u64, |elapsed| elapsed.as_millis() as u64)
}
