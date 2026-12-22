//! 三个事件入口：会话创建、用户输入、工具循环轮结束（设计里的 PostToolUse 事件点）。
//!
//! 接线以用户裁决为准：`session/created`、`loop-lifecycle` 的 `BeforeLoopStart`（用户输入）与
//! `AfterTurnEnd`（工具循环轮结束），不订阅 hook-management 事件。计数每次用户请求重置，所以
//! 恢复会话不需要从 transcript 重建计数；`session/state-restored` 只用于清掉同进程里的陈旧状态。

use context_management_contracts::SessionId;
use context_management_contracts::context::context_dtb::DtbTelemetry;
use serde_json::Value;

use super::estimate;
use super::guidance::{
    format_checkpoint_guidance, format_initial_guidance, format_session_start_guidance,
    format_subagent_start_guidance,
};
use super::tracker::{current_budget, record_checkpoint, record_response_turn};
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
        let state = self.tracker.with_session(conversation_id, |session| {
            session.subagent = agent_id.is_some();
            // 创建通知可能晚于 BeforeLoopStart，不能重置已经开始的 Run。
            if session.subagent && session.window.run_id.is_empty() {
                session.reset("", false);
            }
            session.turns
        });
        let guidance = if agent_id.is_some() {
            // 子代理会话：等价 SessionStart + UserPromptSubmit 的合并注入。
            Some(format_subagent_start_guidance(&self.config))
        } else {
            Some(format_session_start_guidance(&self.config))
        };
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
        self.start_run(session_id, "", false)
    }

    pub(crate) fn start_run(
        &self,
        session_id: &SessionId,
        run: &str,
        subagent: bool,
    ) -> Option<String> {
        if !self.enabled() {
            return None;
        }
        self.tracker
            .with_session(session_id.as_str(), |session| session.reset(run, subagent));
        Some(format_initial_guidance(&self.config))
    }

    pub(crate) fn end_run(&self, session_id: &SessionId, run: &str) {
        self.tracker.end_run(session_id.as_str(), run);
    }

    /// 工具循环轮结束（设计里的 PostToolUse 事件点）：wave batching 计数后按阈值表产出提醒。
    ///
    /// 使用系统时钟；需要确定时间窗的测试走 [`Self::on_turn_end_at`]。
    ///
    /// # 参数
    /// - `session_id`：本轮所属会话。
    /// - `tool_calls`：本轮的模型工具名（按顺序）。
    pub fn on_turn_end(&self, session_id: &SessionId, tool_calls: &[String]) -> Option<String> {
        self.on_turn_end_at(session_id, tool_calls, now_ms())
    }

    /// 带显式到达时刻（毫秒）的轮次结束处理。
    pub fn on_turn_end_at(
        &self,
        session_id: &SessionId,
        tool_calls: &[String],
        now: u64,
    ) -> Option<String> {
        self.on_run_turn_at(session_id, "", tool_calls, std::iter::empty(), now)
    }

    /// results 只包含按调用顺序配对成功的结构化结果。
    pub(crate) fn on_run_turn<'a>(
        &self,
        session_id: &SessionId,
        run: &str,
        tool_calls: &[String],
        results: impl Iterator<Item = (&'a str, &'a Value)>,
    ) -> Option<String> {
        self.on_run_turn_at(session_id, run, tool_calls, results, now_ms())
    }

    pub(super) fn on_run_turn_at<'a>(
        &self,
        session_id: &SessionId,
        run: &str,
        tool_calls: &[String],
        results: impl Iterator<Item = (&'a str, &'a Value)>,
        now: u64,
    ) -> Option<String> {
        if !self.enabled() {
            return None;
        }
        let first = tool_calls.first()?;
        let conversation_id = session_id.as_str();
        let (state, phase, config, subagent) =
            self.tracker
                .update_run(conversation_id, run, |turns, window, subagent| {
                    // 同一批次共用到达时间，首条调用即可确定是否计数。波次合并不丢弃计划更新。
                    let counted = window
                        .wave
                        .observe(ResponseId::Tool(first.clone()), now)
                        .is_some();
                    let used = turns.tool_turns.saturating_add(u32::from(counted));
                    let previous = window.reserve.unwrap_or(self.config.additional_budget);
                    if let Some((done, left)) = window.plan.observe(results) {
                        window.reserve = estimate::projected_total(used, done, left)
                            .map(|total| estimate::reserve(&self.config, total));
                    }
                    // 在检查本轮阈值前应用新预算。文案与阈值必须使用同一份配置快照。
                    let mut config = self.config;
                    config.additional_budget = window.reserve.unwrap_or(config.additional_budget);
                    // 同一波次最多提醒一次。尚未命中时，储备变化可以补发新的阶段提醒。
                    let phase = if counted {
                        window.wave_reminded = false;
                        record_response_turn(turns, &config)
                    } else if !window.wave_reminded && config.additional_budget != previous {
                        record_checkpoint(turns, &config)
                    } else {
                        None
                    }?;
                    window.wave_reminded = true;
                    Some((*turns, phase, config, subagent))
                })?;
        if phase.logs_telemetry() {
            self.emit(DtbTelemetry::checkpoint(
                conversation_id.to_owned(),
                state.tool_turns,
                state.conversation_turns,
                phase,
            ));
        }
        if subagent {
            // 子代理只计数，不注入预算提醒。
            return None;
        }
        agent_telemetry::event!(Debug, "dtb_checkpoint_reached");
        tracing::debug!(
            target: LOG_TARGET,
            phase = phase.telemetry_phase(),
            "dtb_checkpoint_reached"
        );
        Some(format_checkpoint_guidance(phase, &state, &config))
    }
}

/// 系统时钟毫秒。
fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0_u64, |elapsed| elapsed.as_millis() as u64)
}
