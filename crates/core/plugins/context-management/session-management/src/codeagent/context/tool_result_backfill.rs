//! 请求上下文里未配对工具调用的内存回填。
//!
//! 模型回复的工具调用在流式回复完成时即写入会话，工具结果要等工具执行结束才写入；中断、
//! 结果写入失败或子代理 fork 继承父会话时，请求里会出现只有 `ToolUse`、没有 `ToolResult`
//! 的调用。本模块在 `pre/context` 之后、构造请求之前，倒序识别这类调用，并在调用所在消息
//! 之后紧邻补一条 `is_error` 的结果。回填只作用于本次请求的消息副本，不写会话与转录：
//! 真实结果稍后仍按原样写入，下一次请求以真实结果为准。

use std::collections::{HashMap, HashSet};

use model_access_contracts::inference::{AdapterMessage, ContentBlock, MessageContent, Role};

/// 回填结果的正文：表示工具结果已经丢失，模型不应等待它。
pub(super) const LOST_TOOL_RESULT: &str = "tool result lost";

/// 在调用所在消息之后补出缺失的工具结果，返回补出的结果数量。
///
/// 同一消息里的多个未配对调用合并成一条 `Role::User` 消息，结果顺序与调用出现顺序一致；
/// 同一调用标识最多补一次。
pub(super) fn backfill_missing_tool_results(messages: &mut Vec<AdapterMessage>) -> usize {
    let missing = missing_tool_use_ids(messages);
    if missing.is_empty() {
        return 0;
    }
    let mut synthesized = HashSet::new();
    let mut closed = Vec::with_capacity(messages.len() + missing.len());
    for message in std::mem::take(messages) {
        let ids = take_missing_ids(&message, &missing, &mut synthesized);
        closed.push(message);
        if !ids.is_empty() {
            closed.push(missing_results_message(ids));
        }
    }
    *messages = closed;
    synthesized.len()
}

/// 从请求里移除仍在执行的工具调用，返回移除的调用数量。
///
/// 只移除既在 `inflight` 集合里、又确实没有结果的调用；已经有结果的调用保持原样。
/// 调用块被移除后，消息里没有正文也没有其他工具调用的（例如只剩思考块）整条丢弃，
/// 避免把一条空 assistant 消息或只有思考块的消息发给模型。
pub(super) fn remove_inflight_tool_uses(
    messages: &mut Vec<AdapterMessage>,
    inflight: &HashSet<String>,
) -> usize {
    let missing = missing_tool_use_ids(messages);
    let remove: HashSet<String> = inflight.intersection(&missing).cloned().collect();
    if remove.is_empty() {
        return 0;
    }
    let mut kept = Vec::with_capacity(messages.len());
    for mut message in std::mem::take(messages) {
        let mut removed_here = false;
        if let MessageContent::Blocks(blocks) = &mut message.content {
            blocks.retain(|block| match block {
                ContentBlock::ToolUse { id, .. } if remove.contains(id) => {
                    removed_here = true;
                    false
                }
                _ => true,
            });
            if removed_here && !blocks.iter().any(block_is_visible) {
                continue;
            }
        }
        kept.push(message);
    }
    *messages = kept;
    remove.len()
}

/// 内容块是否承载可见信息：正文非空，或存在工具调用。
fn block_is_visible(block: &ContentBlock) -> bool {
    match block {
        ContentBlock::Text { text, .. } => !text.trim().is_empty(),
        ContentBlock::ToolUse { .. } => true,
        _ => false,
    }
}

/// 倒序遍历消息，找出后面没有任何 `ToolResult` 配对的 `ToolUse` 标识。
///
/// 倒序保证结果位于调用之后才算配对；同一标识出现多次时，每个结果最多配对一个调用，
/// 剩余调用进入缺失集合。
fn missing_tool_use_ids(messages: &[AdapterMessage]) -> HashSet<String> {
    let mut later_results: HashMap<String, usize> = HashMap::new();
    let mut missing = HashSet::new();
    for message in messages.iter().rev() {
        let MessageContent::Blocks(blocks) = &message.content else {
            continue;
        };
        for block in blocks.iter().rev() {
            match block {
                ContentBlock::ToolResult { tool_use_id, .. } => {
                    *later_results.entry(tool_use_id.clone()).or_insert(0) += 1;
                }
                ContentBlock::ToolUse { id, .. } => match later_results.get_mut(id) {
                    Some(count) if *count > 0 => *count -= 1,
                    _ => {
                        missing.insert(id.clone());
                    }
                },
                _ => {}
            }
        }
    }
    missing
}

/// 取出一条消息里尚未补过的未配对调用标识，按块出现顺序返回。
fn take_missing_ids(
    message: &AdapterMessage,
    missing: &HashSet<String>,
    synthesized: &mut HashSet<String>,
) -> Vec<String> {
    let MessageContent::Blocks(blocks) = &message.content else {
        return Vec::new();
    };
    let mut ids = Vec::new();
    for block in blocks {
        if let ContentBlock::ToolUse { id, .. } = block
            && missing.contains(id)
            && synthesized.insert(id.clone())
        {
            ids.push(id.clone());
        }
    }
    ids
}

/// 一条承载多个回填结果的用户消息。
fn missing_results_message(ids: Vec<String>) -> AdapterMessage {
    AdapterMessage {
        role: Role::User,
        content: MessageContent::Blocks(
            ids.into_iter()
                .map(|tool_use_id| ContentBlock::ToolResult {
                    tool_use_id,
                    content: Some(MessageContent::Text(LOST_TOOL_RESULT.to_owned())),
                    is_error: Some(true),
                    cache_control: None,
                })
                .collect(),
        ),
    }
}

#[cfg(test)]
#[path = "../../../tests/unit/codeagent/context/tool_result_backfill.rs"]
mod tests;
