//! 估算链的结果组装：锚点分支、兜底分支与埋点。
//!
//! 估算链（AR-EST-A03/A04）：有锚点时 base 取 API usage、追加消息走本地估算；无锚点时整段
//! 本地估算并补上工具定义（消息级估算覆盖不到工具 schema）。

use context_management_contracts::session_management::context::{
    AnchorSource, EstimateAnchor, EstimateBreakdown, MeterError,
};
use context_management_contracts::session_management::pending_deps::ModelId;
use context_management_contracts::session_management::pending_deps::ToolsContext;
use context_management_contracts::session_management::session::Message;
use core_contracts::SessionId;

use super::LOG_TARGET;
use super::context_token_meter::ContextTokenMeter;

/// 估算链命中的阶段，只用于埋点区分锚点与兜底。
type Stage = &'static str;

impl ContextTokenMeter {
    /// 估算链的完整结果（锚点来源 / 锚点位置 / 追加估算 / 是否兜底），供可定位性埋点与测试断言；
    /// [`ContextTokenMeterApi::get_token`](context_management_contracts::session_management::context::ContextTokenMeterApi::get_token)
    /// 取其中的总量。
    pub fn estimate_breakdown(
        &self,
        session_id: &SessionId,
        messages: &[Message],
        tools: &ToolsContext,
        model: &ModelId,
        input_only: bool,
    ) -> Result<EstimateBreakdown, MeterError> {
        let (breakdown, stage) = match self.usage_anchor(messages, input_only) {
            Some((index, base_tokens)) => {
                self.anchored_breakdown(messages, model, index, base_tokens)
            }
            None => self.rough_breakdown(messages, tools, model)?,
        };
        tracing::debug!(
            target: LOG_TARGET,
            session_id = %session_id,
            method = stage,
            model = %model.0,
            estimator = self.estimator_id(model),
            anchor_index = ?breakdown.anchor.index,
            base_tokens = breakdown.anchor.base_tokens,
            appended_rough_tokens = breakdown.appended_rough_tokens,
            total_tokens = breakdown.total_tokens,
            fallback = breakdown.fallback,
            "context_token_estimate"
        );
        Ok(breakdown)
    }

    /// 有锚点：base 取 API usage，只估锚点之后追加的消息。
    /// 工具定义已含在 API usage 里，不重复计入。
    fn anchored_breakdown(
        &self,
        messages: &[Message],
        model: &ModelId,
        index: usize,
        base_tokens: u64,
    ) -> (EstimateBreakdown, Stage) {
        let appended =
            self.rough_token_count_estimation_for_messages(model, &messages[index + 1..]);
        (
            EstimateBreakdown {
                anchor: EstimateAnchor {
                    source: AnchorSource::ApiUsage,
                    base_tokens,
                    message_id: Some(messages[index].id.clone()),
                    index: Some(index),
                },
                appended_rough_tokens: appended,
                total_tokens: base_tokens.saturating_add(appended),
                fallback: false,
            },
            "api_usage_anchor",
        )
    }

    /// 无锚点：整段本地估算，并用工具定义补齐消息估算漏掉的 schema。
    fn rough_breakdown(
        &self,
        messages: &[Message],
        tools: &ToolsContext,
        model: &ModelId,
    ) -> Result<(EstimateBreakdown, Stage), MeterError> {
        let messages_tokens = self.rough_token_count_estimation_for_messages(model, messages);
        let tools_tokens = self.tools_tokens(tools, model)?;
        Ok((
            EstimateBreakdown {
                anchor: EstimateAnchor {
                    source: AnchorSource::Rough,
                    base_tokens: 0,
                    message_id: None,
                    index: None,
                },
                appended_rough_tokens: messages_tokens,
                total_tokens: messages_tokens.saturating_add(tools_tokens),
                fallback: true,
            },
            "local_estimation",
        ))
    }
}
