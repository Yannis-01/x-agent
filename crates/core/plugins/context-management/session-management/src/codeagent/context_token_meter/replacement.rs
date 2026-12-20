//! 消息替换（压缩 / 区间压缩）后的 usage 锚点记账。
//!
//! 目标：让压缩后的上下文尽量复用真实 API usage，只对发生变化的消息做本地估算。
//!
//! 对一次区间替换（旧消息 `prefix + replaced + tail` 替换为 `prefix + replacement + tail`）：
//! - 摘要消息自身记录绝对锚点 `usageAnchor = prefix 统计 + 摘要 token`；
//! - 尾部旧锚点按 `usageDelta = 摘要 token - 被替换消息估算` 修正，仍保留真实 API usage；
//! - 当尾部估算量小于被替换区间估算量时，标记 `usageAnchorOnly`，强制使用摘要锚点、
//!   把尾部留给 `get_token` 的追加估算，避免估算较大的一侧。

use context_management_contracts::context::NormalizedTokenUsage;
use context_management_contracts::context::service::ContextTokenMeterService;
use context_management_contracts::session::Message;
use context_management_contracts::session::MessageExt;
use core_contracts::{ModelRef, SessionId};
use model_access_contracts::inference::ToolSchema;

use super::anchors::{set_usage_anchor_meta, set_usage_anchor_only_meta, set_usage_delta_meta};
use super::context_token_meter::ContextTokenMeter;

/// 一次替换的记账结果。
#[derive(Clone, Debug)]
pub(crate) struct ReplacementAccounting {
    /// 替换前上下文 token 数（输入侧）。
    pub pre_tokens: u64,
    /// 替换后上下文 token 数（输入侧，写入后会由计量服务得出同一口径）。
    pub post_tokens: u64,
}

/// 一次替换的输入。
pub(crate) struct ReplacementInput<'a> {
    pub session_id: &'a SessionId,
    pub old_messages: &'a [Message],
    pub range: (usize, usize),
    pub summary_output_tokens: Option<u64>,
    pub model: &'a ModelRef,
    pub tools: &'a [ToolSchema],
    pub static_usage: Option<u64>,
}

/// 估算一段消息的 token 数；计量服务失败按 0。
fn estimate_messages(
    meter: &ContextTokenMeterService,
    model: &ModelRef,
    messages: &[Message],
) -> u64 {
    meter.api.estimate_messages(messages, model).unwrap_or(0)
}

/// 替换消息里承载摘要的目标下标：优先 `isCompactSummary`，否则第一条非边界消息。
fn summary_target_index(replacement: &[Message]) -> Option<usize> {
    replacement
        .iter()
        .position(|message| {
            message
                .head()
                .meta
                .get("isCompactSummary")
                .and_then(serde_json::Value::as_bool)
                == Some(true)
        })
        .or_else(|| {
            replacement
                .iter()
                .position(|message| !matches!(message, Message::CompactBoundary(_)))
        })
}

/// 计算替换记账并给替换消息写入锚点 meta；没有计量服务时返回 `None`（调用方保持原行为）。
///
/// `replacement` 会被就地写入 `usageAnchor` / `usageDelta` / `usageAnchorOnly`。
pub(crate) fn apply_replacement_accounting(
    input: &ReplacementInput<'_>,
    meter: &ContextTokenMeterService,
    replacement: &mut [Message],
) -> Option<ReplacementAccounting> {
    let (start, end) = input.range;
    if start > end || end >= input.old_messages.len() {
        return None;
    }
    let pre_tokens = meter
        .api
        .get_token(
            input.session_id,
            input.old_messages,
            input.tools,
            input.model,
            true,
        )
        .unwrap_or(0);
    let replaced_tokens = estimate_messages(meter, input.model, &input.old_messages[start..=end]);
    let replacement_estimate = estimate_messages(meter, input.model, replacement);
    let summary_tokens = input.summary_output_tokens.unwrap_or(replacement_estimate);

    let estimated_old = estimate_messages(meter, input.model, input.old_messages);
    let static_estimate = input
        .static_usage
        .unwrap_or_else(|| pre_tokens.saturating_sub(estimated_old));
    let prefix_tokens = if start == 0 {
        static_estimate
    } else {
        let prefix = &input.old_messages[..start];
        let has_anchor = meter
            .api
            .get_last_api_usage(input.session_id, prefix)
            .ok()
            .flatten()
            .is_some();
        if has_anchor {
            meter
                .api
                .get_token(input.session_id, prefix, input.tools, input.model, true)
                .unwrap_or(0)
        } else {
            static_estimate.saturating_add(estimate_messages(meter, input.model, prefix))
        }
    };

    let tail = &input.old_messages[end + 1..];
    let tail_estimate = estimate_messages(meter, input.model, tail);
    let tail_has_anchor = tail.iter().any(ContextTokenMeter::is_usage_anchor);
    let use_tail_anchor = tail_has_anchor && replaced_tokens <= tail_estimate;
    let delta = if use_tail_anchor {
        i64::try_from(summary_tokens)
            .unwrap_or(i64::MAX)
            .saturating_sub(i64::try_from(replaced_tokens).unwrap_or(i64::MAX))
    } else {
        0
    };

    let target_index = summary_target_index(replacement)?;
    let anchor_usage = NormalizedTokenUsage {
        input_tokens: prefix_tokens.saturating_add(summary_tokens),
        output_tokens: 0,
        cache_creation_input_tokens: 0,
        cache_read_input_tokens: 0,
    };
    {
        let target = &mut replacement[target_index];
        set_usage_anchor_meta(target, anchor_usage);
        if use_tail_anchor {
            set_usage_delta_meta(target, delta);
        } else {
            set_usage_anchor_only_meta(target);
        }
    }

    let mut post_messages =
        Vec::with_capacity(input.old_messages.len() - (end - start + 1) + replacement.len());
    post_messages.extend_from_slice(&input.old_messages[..start]);
    post_messages.extend_from_slice(replacement);
    post_messages.extend_from_slice(&input.old_messages[end + 1..]);
    let post_tokens = meter
        .api
        .get_token(
            input.session_id,
            &post_messages,
            input.tools,
            input.model,
            true,
        )
        .unwrap_or(0);
    Some(ReplacementAccounting {
        pre_tokens,
        post_tokens,
    })
}

#[cfg(test)]
#[path = "../../../tests/unit/codeagent/context_token_meter/replacement.rs"]
mod tests;
