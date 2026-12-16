//! 复读纠偏的反馈文案：4 段硬编码 system-reminder 与两条展示层文案。
//!
//! 文案原文取自设计 `### 内容复读检测` 的「反馈文案原文」小节（L1/L2 × 内容/工具）。
//! L1 不注入复读对象，L2 把 `${detail}` 拼进文案；展示层首次与再次命中用不同措辞。

use context_management_contracts::context::context_loopdetect::{LoopLevel, LoopType};

/// 首次命中的展示层文案。
pub(super) const LOOP_DETECTED_MESSAGE: &str = "[Output detected loop, regenerating...]";
/// 再次命中的展示层文案。
pub(super) const LOOP_DETECTED_AGAIN_MESSAGE: &str =
    "[Output detected loop again, applying stricter measures...]";

/// L1 工具复读反馈文案。
const L1_TOOL_CALL_FEEDBACK: &str = "<system-reminder>\nTool-call repetition detected: you have been calling the same tool with the same arguments repeatedly.\nStop repeating this tool call. Reassess the situation — the tool has not produced a useful result, so repeating it will not help.\nIf the previous tool results were insufficient, use a DIFFERENT tool, or a different set of arguments, or explain why the task cannot be completed.\nDo NOT call the same tool with the same arguments again.\nIf you genuinely MUST run the same command again (e.g. polling for a result), use a CronCreate Tool to space your calls more than 5 minutes apart so they are not flagged as rapid repetition.\n</system-reminder>";

/// L1 内容复读反馈文案。
const L1_CONTENT_FEEDBACK: &str = "<system-reminder>\nRepetition detected in your previous output.\nDo NOT reproduce any content from your previous response.\nTake a step back, analyze your previous actions, and rethink your approach.\nIf you are unable to complete the task, explain why and stop.\n</system-reminder>";

/// L2 工具复读反馈文案；`{detail}` 为复读对象占位。
const L2_TOOL_CALL_FEEDBACK: &str = "<system-reminder>\nCRITICAL: Tool-call repetition loop persists.\nYou keep calling the same tool with the same arguments. This is a critical issue.\n*DO NOT* call the same tool with the same arguments again: '{detail}'.\nStop the loop: pick a different tool, change the arguments, complete the task from existing results, or explain why you are stuck.\nIf you genuinely MUST run the same command again (e.g. polling for a result), use a CronCreate Tool to space your calls more than 5 minutes apart so they are not flagged as rapid repetition.\nIf you are unable to complete the task differently, explain why and stop.\n</system-reminder>";

/// L2 内容复读反馈文案；`{detail}` 为复读对象占位。
const L2_CONTENT_FEEDBACK: &str = "<system-reminder>\nCRITICAL: Repetition loop persists.\nYou are repeating the same content pattern. This is a critical issue.\n*DO NOT* continue repeat output: '{detail}'.\nStrip all repeated patterns from your output.\nIf you are unable to complete the task differently, explain why and stop.\n</system-reminder>";

/// 由累计重试次数决定级别：首次 warning，再次及以上 error。
pub(super) fn level_for_retry(retry_count: u32) -> LoopLevel {
    if retry_count >= 2_u32 {
        LoopLevel::Error
    } else {
        LoopLevel::Warning
    }
}

/// 展示层文案：再次命中（error 级）用升级措辞。
pub(super) fn detected_message(level: LoopLevel) -> &'static str {
    match level {
        LoopLevel::Warning => LOOP_DETECTED_MESSAGE,
        LoopLevel::Error => LOOP_DETECTED_AGAIN_MESSAGE,
    }
}

/// 构造纠偏反馈文案。L1 忽略 `detail`，L2 把复读对象拼进 `{detail}` 占位。
pub(super) fn feedback_text(level: LoopLevel, loop_type: LoopType, detail: Option<&str>) -> String {
    match (level, loop_type) {
        (LoopLevel::Warning, LoopType::ConsecutiveIdenticalToolCalls) => {
            L1_TOOL_CALL_FEEDBACK.to_owned()
        }
        (LoopLevel::Warning, LoopType::ChantingIdenticalSentences) => {
            L1_CONTENT_FEEDBACK.to_owned()
        }
        (LoopLevel::Error, LoopType::ConsecutiveIdenticalToolCalls) => {
            L2_TOOL_CALL_FEEDBACK.replace("{detail}", detail.unwrap_or_default())
        }
        (LoopLevel::Error, LoopType::ChantingIdenticalSentences) => {
            L2_CONTENT_FEEDBACK.replace("{detail}", detail.unwrap_or_default())
        }
    }
}

/// 按字符数截断，保留 `max_chars` 以内并追加省略号。
///
/// 复读对象直接来自模型输出：进入载荷与反馈文案前必须截断，避免整段输出被搬运。
pub(super) fn truncate_chars(text: &str, max_chars: usize) -> String {
    let mut out = String::new();
    for (count, ch) in text.chars().enumerate() {
        if count >= max_chars {
            out.push('…');
            return out;
        }
        out.push(ch);
    }
    out
}
