//! usage 锚点回溯：从消息序列里确定「当前上下文的真实用量基准」。
//!
//! 锚点是估算链的第一级（AR-EST-A01/A02/A03）：API 返回的 usage 已经包含工具定义、系统提示词
//! 与模板开销，比任何本地折算都准；只有在没有可用锚点时，才整段交给本地估算链。
//!
//! 压缩/区间压缩产生的摘要消息可以在消息头 meta 里携带三类记录，让估算在压缩后尽量少：
//! - `usageAnchor`：摘要消息自身作为锚点的绝对 usage（绝对基准，后续替换不会重复叠加）；
//! - `usageDelta`：本次替换对「摘要之后」的旧 assistant usage 锚点的修正量
//!   （摘要 token - 被替换消息 token）；
//! - `usageAnchorOnly`：只使用摘要锚点，忽略摘要之后的旧 assistant 锚点（尾部估算更小时）。

use context_management_contracts::context::NormalizedTokenUsage;
use context_management_contracts::session::Message;
use context_management_contracts::session::MessageExt;
use serde_json::Value;

use super::context_token_meter::ContextTokenMeter;

/// 摘要消息 meta 中的绝对 usage 锚点键。
pub(crate) const USAGE_ANCHOR_META: &str = "usageAnchor";
/// 摘要消息 meta 中对后续旧锚点的修正量键（摘要 token - 被替换消息 token）。
pub(crate) const USAGE_DELTA_META: &str = "usageDelta";
/// 修正量作用的截止时刻：只有该时刻及之前的旧 assistant 锚点才应用修正量。
pub(crate) const USAGE_DELTA_UNTIL_META: &str = "usageDeltaUntil";
/// 摘要消息 meta 中的「只用摘要锚点」开关键。
pub(crate) const USAGE_ANCHOR_ONLY_META: &str = "usageAnchorOnly";

/// 把 usage 写成可持久化的消息 meta 值。
pub(crate) fn usage_anchor_value(usage: NormalizedTokenUsage) -> Value {
    serde_json::json!({
        "input_tokens": usage.input_tokens,
        "output_tokens": usage.output_tokens,
        "cache_creation_input_tokens": usage.cache_creation_input_tokens,
        "cache_read_input_tokens": usage.cache_read_input_tokens,
    })
}

/// 在消息头 meta 写入绝对 usage 锚点。
pub(crate) fn set_usage_anchor_meta(message: &mut Message, usage: NormalizedTokenUsage) {
    clear_usage_meta(message);
    message
        .head_mut()
        .meta
        .insert(USAGE_ANCHOR_META.to_owned(), usage_anchor_value(usage));
}

/// 清掉消息上已有的压缩用量记录，避免重算时保留上一次的锚点模式。
pub(crate) fn clear_usage_meta(message: &mut Message) {
    let meta = &mut message.head_mut().meta;
    meta.remove(USAGE_ANCHOR_META);
    meta.remove(USAGE_DELTA_META);
    meta.remove(USAGE_DELTA_UNTIL_META);
    meta.remove(USAGE_ANCHOR_ONLY_META);
}

/// 在消息头 meta 写入本次替换对后续旧锚点的修正量。
pub(crate) fn set_usage_delta_meta(message: &mut Message, delta: i64) {
    let head = message.head_mut();
    let until = head.timestamp.clone();
    head.meta
        .insert(USAGE_DELTA_META.to_owned(), Value::from(delta));
    head.meta
        .insert(USAGE_DELTA_UNTIL_META.to_owned(), Value::String(until));
}

/// 在消息头 meta 标记只用摘要锚点、忽略后续旧 assistant 锚点。
pub(crate) fn set_usage_anchor_only_meta(message: &mut Message) {
    message
        .head_mut()
        .meta
        .insert(USAGE_ANCHOR_ONLY_META.to_owned(), Value::Bool(true));
}

/// 读取摘要消息 meta 中的绝对 usage 锚点；字段缺失按 0，全零对象按没有锚点处理。
pub(crate) fn summary_usage_anchor(message: &Message) -> Option<NormalizedTokenUsage> {
    let value = message.head().meta.get(USAGE_ANCHOR_META)?;
    let object = value.as_object()?;
    let field = |name: &str| object.get(name).and_then(Value::as_u64).unwrap_or(0);
    let usage = NormalizedTokenUsage {
        input_tokens: field("input_tokens"),
        output_tokens: field("output_tokens"),
        cache_creation_input_tokens: field("cache_creation_input_tokens"),
        cache_read_input_tokens: field("cache_read_input_tokens"),
    };
    (usage != NormalizedTokenUsage::default()).then_some(usage)
}

/// 最近一条带绝对锚点的摘要消息下标。
fn last_summary_anchor_index(messages: &[Message]) -> Option<usize> {
    messages
        .iter()
        .enumerate()
        .rev()
        .find(|(_, message)| summary_usage_anchor(message).is_some())
        .map(|(index, _)| index)
}

/// 一条替换修正记录：摘要位置、作用截止时刻与修正量。
struct ReplacementDelta {
    index: usize,
    until: String,
    delta: i64,
}

/// 收集全部替换修正记录。
fn replacement_deltas(messages: &[Message]) -> Vec<ReplacementDelta> {
    let mut deltas = Vec::new();
    for (index, message) in messages.iter().enumerate() {
        let meta = &message.head().meta;
        let Some(delta) = meta.get(USAGE_DELTA_META).and_then(Value::as_i64) else {
            continue;
        };
        let until = meta
            .get(USAGE_DELTA_UNTIL_META)
            .and_then(Value::as_str)
            .map(str::to_owned)
            .unwrap_or_else(|| message.head().timestamp.clone());
        deltas.push(ReplacementDelta {
            index,
            until,
            delta,
        });
    }
    deltas
}

/// 锚点是否早于修正记录的截止时刻；时间戳缺失或解析失败时按旧锚点处理。
fn before_until(timestamp: &str, until: &str) -> bool {
    match (
        chrono::DateTime::parse_from_rfc3339(timestamp),
        chrono::DateTime::parse_from_rfc3339(until),
    ) {
        (Ok(anchor), Ok(until)) => anchor <= until,
        _ => true,
    }
}

/// 某个锚点之前、且创建时间不晚于截止时刻的修正量合计。
fn delta_for_anchor(
    deltas: &[ReplacementDelta],
    anchor_index: usize,
    anchor_timestamp: &str,
) -> i64 {
    deltas
        .iter()
        .filter(|record| {
            record.index < anchor_index && before_until(anchor_timestamp, &record.until)
        })
        .fold(0_i64, |total, record| total.saturating_add(record.delta))
}

/// 修正量的作用结果：输入侧总量精确加减，输出保持不变；缓存并入普通输入保持总量不漂移。
fn adjust_usage(usage: NormalizedTokenUsage, delta: i64) -> NormalizedTokenUsage {
    if delta == 0 {
        return usage;
    }
    let total_input = usage
        .input_tokens
        .saturating_add(usage.cache_creation_input_tokens)
        .saturating_add(usage.cache_read_input_tokens);
    let adjusted_input = if delta >= 0 {
        total_input.saturating_add(u64::try_from(delta).unwrap_or(u64::MAX))
    } else {
        total_input.saturating_sub(delta.unsigned_abs())
    };
    NormalizedTokenUsage {
        input_tokens: adjusted_input,
        output_tokens: usage.output_tokens,
        cache_creation_input_tokens: 0,
        cache_read_input_tokens: 0,
    }
}

impl ContextTokenMeter {
    /// usage 锚点回溯：返回最早的同响应兄弟记录下标与该记录的 base token。
    ///
    /// 三步：从尾部找最近一条有效 usage；向前回溯同一响应的并行拆分记录
    /// （交错的 tool_result 跨越继续，不同响应的助手消息终止），遇压缩边界停止。
    /// 摘要消息带 `usageAnchor` 时作为锚点；带 `usageAnchorOnly` 时忽略其后旧助手锚点；
    /// 其余旧助手锚点按之前的 `usageDelta` 累计修正。
    pub(super) fn usage_anchor(
        &self,
        messages: &[Message],
        input_only: bool,
    ) -> Option<(usize, u64)> {
        let deltas = replacement_deltas(messages);
        let last_summary = last_summary_anchor_index(messages);
        if let Some(index) = last_summary
            && messages[index]
                .head()
                .meta
                .get(USAGE_ANCHOR_ONLY_META)
                .and_then(Value::as_bool)
                == Some(true)
        {
            let usage = summary_usage_anchor(&messages[index])?;
            return Some((index, Self::usage_base(usage, input_only)));
        }
        let floor = last_summary.map_or(0, |index| index + 1);
        // 显式循环而非 find_map：压缩边界要终止整个回溯，不能只跳过该条记录。
        let mut anchor_index = None;
        for index in (floor..messages.len()).rev() {
            if matches!(messages[index], Message::CompactBoundary(_)) {
                break;
            }
            if Self::is_assistant_usage_anchor(&messages[index]) {
                anchor_index = Some(index);
                break;
            }
        }
        if let Some(anchor_index) = anchor_index {
            let anchor = messages[anchor_index].conversation()?;
            let anchor_timestamp = &messages[anchor_index].head().timestamp;
            let anchor_response_id = anchor.model_response_id.as_deref();
            let mut earliest = anchor_index;
            let mut base_tokens = Self::usage_base(
                adjust_usage(
                    anchor.usage.unwrap_or_default(),
                    delta_for_anchor(&deltas, anchor_index, anchor_timestamp),
                ),
                input_only,
            );
            let mut cursor = anchor_index;
            while cursor > floor {
                let prior_index = cursor - 1;
                let prior = &messages[prior_index];
                if matches!(prior, Message::CompactBoundary(_)) {
                    break;
                }
                let prior_body = prior.conversation();
                match (
                    prior_body.and_then(|body| body.model_response_id.as_deref()),
                    anchor_response_id,
                ) {
                    // 同一响应的更早拆分记录：锚点前移到该记录继续回溯。
                    (Some(prior_id), Some(anchor_id)) if prior_id == anchor_id => {
                        if let Some(usage) = prior_body
                            .and_then(|body| body.usage)
                            .filter(|usage| *usage != NormalizedTokenUsage::default())
                        {
                            base_tokens = Self::usage_base(
                                adjust_usage(
                                    usage,
                                    delta_for_anchor(
                                        &deltas,
                                        prior_index,
                                        &messages[prior_index].head().timestamp,
                                    ),
                                ),
                                input_only,
                            );
                        }
                        earliest = prior_index;
                        cursor = prior_index;
                    }
                    // 不同响应的助手消息：回溯终止，不用上一轮的用量。
                    _ if matches!(prior, Message::Assistant(_)) => break,
                    // user / tool / 附件消息：交错的 tool_result 必须跨过并计入追加估算。
                    _ => cursor = prior_index,
                }
            }
            return Some((earliest, base_tokens));
        }
        // 摘要之后的尾部没有助手锚点：退回摘要自身的绝对锚点。
        if let Some(index) = last_summary {
            let usage = summary_usage_anchor(&messages[index])?;
            return Some((index, Self::usage_base(usage, input_only)));
        }
        None
    }

    /// 当前上下文的最近一次有效 API usage（含压缩摘要记录的锚点及其修正量）。
    pub(in crate::codeagent) fn last_api_usage(
        messages: &[Message],
    ) -> Option<NormalizedTokenUsage> {
        let deltas = replacement_deltas(messages);
        let last_summary = last_summary_anchor_index(messages);
        if let Some(index) = last_summary
            && messages[index]
                .head()
                .meta
                .get(USAGE_ANCHOR_ONLY_META)
                .and_then(Value::as_bool)
                == Some(true)
        {
            return summary_usage_anchor(&messages[index]);
        }
        let floor = last_summary.map_or(0, |index| index + 1);
        for index in (floor..messages.len()).rev() {
            if matches!(messages[index], Message::CompactBoundary(_)) {
                break;
            }
            if Self::is_assistant_usage_anchor(&messages[index]) {
                let usage = messages[index]
                    .conversation()
                    .and_then(|body| body.usage)
                    .unwrap_or_default();
                return Some(adjust_usage(
                    usage,
                    delta_for_anchor(&deltas, index, &messages[index].head().timestamp),
                ));
            }
        }
        last_summary.and_then(|index| summary_usage_anchor(&messages[index]))
    }

    /// 助手消息能否作为 usage 锚点：非合成占位、非 API 错误，且用量非全零
    /// （流式未完成时 JSONL 里会留下全零记录，跳过继续回溯）。
    fn is_assistant_usage_anchor(message: &Message) -> bool {
        message.conversation().is_some_and(|body| {
            matches!(message, Message::Assistant(_))
                && !body.synthesized
                && !body.is_api_error
                && body
                    .usage
                    .is_some_and(|usage| usage != NormalizedTokenUsage::default())
        })
    }

    /// 一条消息能否作为 usage 锚点：助手消息或带绝对锚点的摘要消息。
    pub(in crate::codeagent) fn is_usage_anchor(message: &Message) -> bool {
        summary_usage_anchor(message).is_some() || Self::is_assistant_usage_anchor(message)
    }
    /// 锚点的 base token：输入侧含缓存读写，`input_only` 时不加输出（AR-EST-A01）。
    fn usage_base(usage: NormalizedTokenUsage, input_only: bool) -> u64 {
        let input = usage
            .input_tokens
            .saturating_add(usage.cache_creation_input_tokens)
            .saturating_add(usage.cache_read_input_tokens);
        if input_only {
            input
        } else {
            input.saturating_add(usage.output_tokens)
        }
    }
}
