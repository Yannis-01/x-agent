//! `context-history-prune`：轮次开始前的历史裁剪（软/硬两档粘性投影）。
//!
//! 职责边界（设计 sr.compact-history-prune.pressure_prune / cycle_reset）：每轮发送前估算上下文
//! 压力，达软/硬档线时把旧工具结果投影成裁剪后的非持久化副本，经 `SessionApi::replace_message`
//! 写回内存消息视图。副本 `is_persist=false`，重放（重启/恢复）时按转录重建得到原文，持久化
//! 转录原样保留；档位在本周期内只置位一次，已置位档位的投影对后续轮次保持粘性。
//!
//! 接线（以用户裁决为准）：订阅 `agent-runtime/loop-lifecycle` 的 `BeforeTurnStart` 阶段——它在
//! `run_context_assembly` 之前 `await`，因此投影先于上下文组装生效；周期重置订阅
//! `compact/completed`，会话关闭时丢弃该会话状态。
//!
//! 模块划分：
//! - `pressure`：压力评估、阈值覆写与档位判定；
//! - `projection`：只读工具结果的纯函数投影裁剪；
//! - `cycle`：per-session 粘性周期状态；
//! - `telemetry`：四类遥测事件。

mod cycle;
mod pressure;
mod projection;
mod telemetry;

pub use cycle::SessionCycleStates;
pub use pressure::{
    DEFAULT_HARD_TRIGGER_PCT, DEFAULT_SOFT_TRIGGER_PCT, ENV_HARD_TRIGGER_PCT, ENV_SOFT_TRIGGER_PCT,
    OUTPUT_RESERVE_LIMIT, PressureEstimate, PressureThresholds, active_stage,
    calculate_history_prune_pressure, decide_history_prune_stages, effective_input_budget,
    parse_threshold,
};
pub use projection::{
    HARD_KEEP_HEAD_CHARS, HARD_PROTECTED_USER_TURNS, IMAGE_BASE64_BYTES_PER_TOKEN,
    IMAGE_PLACEHOLDER, MCP_TOOL_PREFIX, PERSISTED_OUTPUT_PREFIX, ProjectionOutcome, PruneGroup,
    PrunedMessage, SOFT_KEEP_HEAD_CHARS, SOFT_KEEP_TAIL_CHARS, SOFT_PROTECTED_USER_TURNS,
    SOFT_TRIGGER_CHARS_PER_RESULT, StagePolicy, TEXT_CHARS_PER_TOKEN, TRIM_MARKER, ToolIndex,
    ToolUseInfo, index_tool_uses, is_read_only_bash_command, is_read_only_tool, project_messages,
    prune_text,
};
pub use telemetry::LOG_TARGET;

use std::collections::HashMap;
use std::sync::Arc;
use std::sync::Mutex;

use context_management_contracts::context::context_history_prune::{
    CycleResetReason, CycleState, HistoryPruneResult, HistoryPruneStage,
};
use context_management_contracts::context::service::ContextTokenMeterService;
use context_management_contracts::session::service::SessionService;
use context_management_contracts::session::{Message, MessageExt, MessageId, MessageRange};
use core_contracts::{ModelRef, SessionId};

/// 轮次开始前的历史裁剪器：持有会话服务、计量能力与全部会话的粘性周期状态。
pub struct HistoryPruner {
    session: Arc<SessionService>,
    meter: Option<Arc<ContextTokenMeterService>>,
    thresholds: PressureThresholds,
    stages: SessionCycleStates,
    /// 每会话的投影写回串行锁：同一会话的并发轮次开始不能互相覆盖投影。
    locks: Mutex<HashMap<SessionId, Arc<tokio::sync::Mutex<()>>>>,
}

impl HistoryPruner {
    /// 用会话服务、计量能力与阈值构造；阈值缺省取设计默认值，环境变量覆写在适配层读取。
    pub fn new(
        session: Arc<SessionService>,
        meter: Option<Arc<ContextTokenMeterService>>,
        thresholds: PressureThresholds,
    ) -> Self {
        Self {
            session,
            meter,
            thresholds,
            stages: SessionCycleStates::new(),
            locks: Mutex::new(HashMap::new()),
        }
    }

    /// 当前阈值。
    pub fn thresholds(&self) -> &PressureThresholds {
        &self.thresholds
    }

    /// 处理一次轮次开始：评估 → 决策 → 投影 → 写回视图 → 遥测。
    ///
    /// 估算不可用（计量服务缺席或估算出错）、消息为空或没有可裁内容时安全降级：视图不变、
    /// 无档位、不置位，主流程不受影响。
    ///
    /// # 参数
    /// - `session_id`：本次轮次的会话 ID。
    /// - `model`：本次轮次的模型。
    ///
    /// # 返回值
    /// 裁剪结果；`stage` 为实际生效档位，未裁剪任何内容时为 `None`。
    pub async fn on_turn_start(
        &self,
        session_id: &SessionId,
        model: &ModelRef,
    ) -> HistoryPruneResult {
        // 同一会话的轮次开始必须串行：并发生成的软/硬档副本会互相覆盖（见 write_back 的注释）。
        let lock = self.session_lock(session_id);
        let _guard = lock.lock().await;
        let view = match self.session.api.get_session_messages(session_id, None) {
            Ok(view) => view,
            Err(error) => {
                agent_telemetry::event!(
                    Warn,
                    "history_prune_session_view_unavailable",
                    session_id = &session_id,
                );
                tracing::warn!(
                    target: LOG_TARGET,
                    session_id = %session_id,
                    "error.type" = crate::diagnostics::session_error_type(&error),
                    "history_prune_session_view_unavailable"
                );
                return HistoryPruneResult::unchanged(&[]);
            }
        };
        let messages: &[Message] = &view.messages;
        let Some(meter) = self.meter.as_ref() else {
            telemetry::estimate_failed(session_id, "service_unavailable");
            return HistoryPruneResult::unchanged(messages);
        };
        let estimate =
            match calculate_history_prune_pressure(meter.api.as_ref(), session_id, model, messages)
            {
                Ok(estimate) => estimate,
                Err(_) => {
                    telemetry::estimate_failed(session_id, "token_estimate");
                    return HistoryPruneResult::unchanged(messages);
                }
            };
        let cycle = self.stages.state(session_id);
        let decision = decide_history_prune_stages(estimate.pressure, &self.thresholds);
        let active = active_stage(decision, cycle);
        if active == HistoryPruneStage::None {
            return HistoryPruneResult::unchanged(messages);
        }
        let tools = index_tool_uses(messages);
        let outcome = project_messages(messages, active, &tools);
        if !outcome.did_prune() {
            // 全在保护窗口、全低于单结果门槛或没有只读结果：不置位，后续压力升高仍可重试。
            // 本周期已有生效档位时保留粘性档位——此时视图里的投影仍然有效。
            return HistoryPruneResult::unchanged_stage(messages, active);
        }
        // 先写回、再按**成功**的写回置位：全部写回失败时不能落下"已应用"的粘性档位与遥测。
        let (result, written) = self
            .write_back(session_id, messages, &outcome, active)
            .await;
        if written == 0_usize {
            let applied = self.stages.state(session_id).applied_stage();
            return HistoryPruneResult::unchanged_stage(messages, applied);
        }
        self.stages.mark_applied(session_id, decision.stage());
        telemetry::applied(session_id, &result);
        result
    }

    /// 取该会话的串行锁：同一会话的投影写回不会并发覆盖彼此。
    fn session_lock(&self, session_id: &SessionId) -> Arc<tokio::sync::Mutex<()>> {
        let mut locks = self
            .locks
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        Arc::clone(
            locks
                .entry(session_id.clone())
                .or_insert_with(|| Arc::new(tokio::sync::Mutex::new(()))),
        )
    }

    /// 把裁剪副本逐条写回内存视图，返回投影后的消息视图与统计。
    async fn write_back(
        &self,
        session_id: &SessionId,
        messages: &[Message],
        outcome: &ProjectionOutcome,
        active: HistoryPruneStage,
    ) -> (HistoryPruneResult, usize) {
        let mut projected = messages.to_vec();
        let mut written = 0_usize;
        let mut freed_tokens = 0_u64;
        for group in &outcome.groups {
            let range = MessageRange {
                start: group.message_id.clone(),
                end: group.message_id.clone(),
            };
            // 写回是内存视图操作：新消息 is_persist=false，不产生操作条目、不写转录。
            // 替换区间按消息标识定位首行到末行，所以 `group.rows` 带上了这条消息的全部行。
            let replaced = self
                .session
                .api
                .replace_message(session_id, range, group.rows.clone(), None)
                .await;
            match replaced {
                Ok(_) => {
                    written += 1_usize;
                    freed_tokens += group.freed_tokens;
                    splice_message_rows(&mut projected, &group.message_id, &group.rows);
                }
                Err(_) => {
                    agent_telemetry::event!(
                        Warn,
                        "history_prune_write_back_failed",
                        session_id = &session_id,
                    );
                    tracing::warn!(
                        target: LOG_TARGET,
                        session_id = %session_id,
                        "error.type" = "message_write",
                        "history_prune_write_back_failed"
                    )
                }
            }
        }
        // 统计只报成功写回的部分；一条都没写回时调用方按 noop 处理。
        let (soft, hard) = match active {
            HistoryPruneStage::Hard => (0_u32, written as u32),
            _ => (written as u32, 0_u32),
        };
        (
            HistoryPruneResult {
                messages: projected,
                stage: active,
                estimated_tokens_freed: freed_tokens,
                soft_trimmed_results: soft,
                hard_trimmed_results: hard,
            },
            written,
        )
    }

    /// 读取会话当前的周期状态。
    pub fn cycle_state(&self, session_id: &SessionId) -> CycleState {
        self.stages.state(session_id)
    }

    /// 无条件重置会话的周期状态，返回重置前的状态。
    pub fn reset_cycle(&self, session_id: &SessionId, reason: CycleResetReason) -> CycleState {
        self.reset_cycle_traced(session_id, reason, None)
    }

    /// 同 [`Self::reset_cycle`]，附带压缩完成事件的操作标识用于遥测关联。
    pub fn reset_cycle_traced(
        &self,
        session_id: &SessionId,
        reason: CycleResetReason,
        operation_id: Option<&str>,
    ) -> CycleState {
        let before = self.stages.reset(session_id);
        let after = self.stages.state(session_id);
        telemetry::cycle_reset(session_id, reason, before, after, operation_id);
        before
    }

    /// 会话关闭：丢弃该会话的周期状态。
    pub fn forget_session(&self, session_id: &SessionId) -> bool {
        let mut locks = self
            .locks
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        locks.remove(session_id);
        self.stages.forget(session_id)
    }
}

/// 把视图里某条逻辑消息的全部行替换成给定行（写回成功后同步本地视图副本）。
fn splice_message_rows(projected: &mut Vec<Message>, id: &MessageId, rows: &[Message]) {
    let Some(start) = projected
        .iter()
        .position(|message| message.head().id == *id)
    else {
        return;
    };
    let end = projected
        .iter()
        .rposition(|message| message.head().id == *id)
        .unwrap_or(start);
    projected.splice(start..=end, rows.iter().cloned());
}

#[cfg(test)]
#[path = "../../../tests/unit/codeagent/context_history_prune/tests.rs"]
mod tests;
