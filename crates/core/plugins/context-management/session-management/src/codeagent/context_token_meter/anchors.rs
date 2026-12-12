//! usage 锚点回溯：从消息序列里确定「当前上下文的真实用量基准」。
//!
//! 锚点是估算链的第一级（AR-EST-A01/A02/A03）：API 返回的 usage 已经包含工具定义、系统提示词
//! 与模板开销，比任何本地折算都准；只有在没有可用锚点时，才整段交给本地估算链。

use context_management_contracts::context::NormalizedTokenUsage;
use context_management_contracts::session::Message;
use context_management_contracts::session::MessageExt;

use super::context_token_meter::ContextTokenMeter;

impl ContextTokenMeter {
    /// usage 锚点回溯：返回最早的同响应兄弟记录下标与该记录的 base token。
    ///
    /// 三步：从尾部找最近一条有效 usage；向前回溯同一响应的并行拆分记录
    /// （交错的 tool_result 跨越继续，不同响应的助手消息终止），遇压缩边界停止。
    pub(super) fn usage_anchor(
        &self,
        messages: &[Message],
        input_only: bool,
    ) -> Option<(usize, u64)> {
        // 显式循环而非 find_map：压缩边界要终止整个回溯，不能只跳过该条记录。
        let mut anchor_index = None;
        for (index, message) in messages.iter().enumerate().rev() {
            if matches!(message, Message::CompactBoundary(_)) {
                break;
            }
            if Self::is_usage_anchor(message) {
                anchor_index = Some(index);
                break;
            }
        }
        let anchor_index = anchor_index?;
        let anchor = messages[anchor_index].conversation()?;
        let anchor_response_id = anchor.model_response_id.as_deref();
        let mut earliest = anchor_index;
        let mut base_tokens = Self::usage_base(anchor.usage.unwrap_or_default(), input_only);
        let mut cursor = anchor_index;
        while let Some(prior_index) = cursor.checked_sub(1) {
            let prior = &messages[prior_index];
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
                        base_tokens = Self::usage_base(usage, input_only);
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
        Some((earliest, base_tokens))
    }

    /// 一条消息能否作为 usage 锚点：助手消息、非合成占位、非 API 错误，且用量非全零
    /// （流式未完成时 JSONL 里会留下全零记录，跳过继续回溯）。
    pub(in crate::codeagent) fn is_usage_anchor(message: &Message) -> bool {
        message.conversation().is_some_and(|body| {
            matches!(message, Message::Assistant(_))
                && !body.synthesized
                && !body.is_api_error
                && body
                    .usage
                    .is_some_and(|usage| usage != NormalizedTokenUsage::default())
        })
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
