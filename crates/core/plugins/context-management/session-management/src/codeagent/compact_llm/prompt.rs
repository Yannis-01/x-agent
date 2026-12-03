//! 压缩提示词内置模块：禁工具前导、全量/部分提示词、摘要格式化与消息切分。
//!
//! 提示词是 compact-llm 的内部步骤，不是独立插件；`select_messages` 只做纯字符串/索引
//! 演算，引擎在调用模型前用它确定摘要段与保留段。

use context_management_contracts::context_management::session_management::compact::{
    CompactDirection, CompactError,
};
use context_management_contracts::context_management::session_management::session::{
    Message, MessageBlock, MessageId, MessageKind, MessageRole,
};

const NO_TOOLS_PREAMBLE: &str = "\
CRITICAL: Respond with TEXT ONLY. Do NOT call any tools.

- Do NOT use Read, Bash, Grep, Glob, Edit, Write, or ANY other tool.
- You already have all the context you need in the conversation.
- Tool calls will be REJECTED and will waste your only turn.

CRITICAL LANGUAGE RULE - HIGHEST PRIORITY:
Identify the primary language used by the user in their messages and write the
ENTIRE summary in that language. Ignore system-generated prompts when
determining the language. Do NOT default to English.

";

const DETAILED_ANALYSIS_INSTRUCTION: &str = "\
Before your final summary, wrap your analysis in <analysis> tags. Analyze the
conversation chronologically and identify the user's requests, your approach,
key decisions, files, code snippets, failures and fixes. Then double-check the
summary for technical accuracy and completeness.

";

const FULL_SECTIONS: &str = "\
Your summary must include the following sections:

1. Primary Request and Intent: capture every explicit request and intent.
2. Key Technical Concepts: technologies, frameworks and abstractions.
3. Files and Code Sections: files read, created or edited, with important snippets.
4. Errors and fixes: failures, root causes and the fixes, including user feedback.
5. Problem Solving: solved problems and ongoing troubleshooting.
6. All user messages: every user message that is not a tool result.
7. Pending Tasks: tasks explicitly requested and still open.
8. Current Work: precisely what was in progress immediately before compaction.
9. Optional Next Step: the next step that follows the most recent request.
10. Important Constraints: project rules, invariants and decisions that must survive.
11. References: paths, commands and identifiers needed to continue the work.

";

const PARTIAL_UP_TO_SECTIONS: &str = "\
Your summary must include the following sections:

1. Primary Request and Intent from the summarized messages.
2. Key Technical Concepts.
3. Files and Code Sections.
4. Errors and fixes.
5. Problem Solving.
6. All user messages from the summarized messages.
7. Pending Tasks.
8. Current Work.
9. Optional Next Step.
10. Important Constraints.
11. References.

";

const PARTIAL_FROM_SECTIONS: &str = "\
Your summary must include the following sections:

1. Primary Request and Intent from the recent messages.
2. Key Technical Concepts discussed recently.
3. Files and Code Sections examined, modified or created recently.
4. Errors and fixes.
5. Problem Solving.
6. All user messages from the recent portion.
7. Pending Tasks.
8. Current Work immediately before this summary.
9. Optional Next Step related to the recent work.
10. Important Constraints.
11. References.

";

fn with_instructions(mut prompt: String, instructions: Option<&str>) -> String {
    if let Some(instructions) = instructions
        .map(str::trim)
        .filter(|value| !value.is_empty())
    {
        prompt.push_str("Additional summarization instructions from the user:\n");
        prompt.push_str(instructions);
        prompt.push_str("\n\n");
    }
    prompt
}

/// 全量压缩提示词：禁工具前导 + 语言规则 + 分析指令 + 11 分节要求 + 可选自定义指令。
pub fn full_compact_prompt(instructions: Option<&str>) -> String {
    let prompt = format!(
        "{NO_TOOLS_PREAMBLE}Your task is to create a detailed summary of the conversation so far.\n\n\
         {DETAILED_ANALYSIS_INSTRUCTION}{FULL_SECTIONS}\
         Return an <analysis> block followed by a <summary> block.\n\n"
    );
    with_instructions(prompt, instructions)
}

/// 部分压缩提示词：`UpTo` 面向后续工作，`From` 聚焦最近保留段之后的消息。
pub fn partial_compact_prompt(direction: CompactDirection, instructions: Option<&str>) -> String {
    let scope = match direction {
        CompactDirection::UpTo => {
            "This summary will be placed at the start of a continuing session; newer messages \
             that build on this context will follow after your summary (you do not see them here). \
             Summarize thoroughly so that someone reading only your summary and then the newer \
             messages can fully understand what happened and continue the work."
        }
        CompactDirection::From => {
            "Your task is to create a detailed summary of the RECENT portion of the conversation - \
             the messages that follow earlier retained context. The earlier messages are kept \
             intact and do NOT need to be summarized."
        }
    };
    let sections = match direction {
        CompactDirection::UpTo => PARTIAL_UP_TO_SECTIONS,
        CompactDirection::From => PARTIAL_FROM_SECTIONS,
    };
    let prompt = format!(
        "{NO_TOOLS_PREAMBLE}{scope}\n\n{DETAILED_ANALYSIS_INSTRUCTION}{sections}\
         Return an <analysis> block followed by a <summary> block.\n\n"
    );
    with_instructions(prompt, instructions)
}

/// 去掉模型草稿区并把 `<summary>` 标签转为可读标题。
#[allow(dead_code, reason = "compact 主流程组装摘要消息时使用")]
pub fn format_compact_summary(raw: &str) -> String {
    let without_analysis = strip_analysis(raw);
    if let Some(inner) = summary_inner(&without_analysis) {
        format!("Compact summary\n{}", inner.trim())
    } else {
        format!("Compact summary\n{}", without_analysis.trim())
    }
}

/// 提取纯模型摘要正文：去掉 analysis 草稿，优先返回 `<summary>` 内的文本。
pub fn extract_raw_summary(raw: &str) -> String {
    let without_analysis = strip_analysis(raw);
    summary_inner(&without_analysis)
        .map(|inner| inner.trim().to_owned())
        .unwrap_or_else(|| without_analysis.trim().to_owned())
}

fn strip_analysis(raw: &str) -> String {
    let Some(start) = raw.find("<analysis>") else {
        return raw.to_owned();
    };
    let Some(end) = raw[start..].find("</analysis>") else {
        return raw.to_owned();
    };
    let end = start + end + "</analysis>".len();
    format!("{}{}", &raw[..start], &raw[end..])
}

fn summary_inner(raw: &str) -> Option<String> {
    let start = raw.find("<summary>")? + "<summary>".len();
    // 用最后一个闭合标签，避免摘要正文里出现字面量 `</summary>` 时被提前截断。
    let end = raw[start..].rfind("</summary>")? + start;
    Some(raw[start..end].to_owned())
}

/// 按部分压缩方向切出摘要段与保留段；全量压缩返回全部消息。
pub fn select_messages(
    messages: &[Message],
    direction: Option<CompactDirection>,
    message_id: Option<&MessageId>,
) -> Result<(Vec<Message>, Vec<Message>), CompactError> {
    let (direction, message_id) = match (direction, message_id) {
        (None, None) => return Ok((messages.to_vec(), Vec::new())),
        (Some(direction), Some(message_id)) => (direction, message_id),
        _ => {
            return Err(CompactError::ValidationFailed(
                "partial compaction requires both direction and pivot message".to_owned(),
            ));
        }
    };
    let Some(pivot) = messages
        .iter()
        .position(|message| &message.id == message_id)
    else {
        return Err(CompactError::ValidationFailed(format!(
            "pivot message {} not found",
            message_id.0
        )));
    };
    let (summarized, kept) = match direction {
        CompactDirection::UpTo => (&messages[..pivot], &messages[pivot..]),
        CompactDirection::From => (&messages[pivot..], &messages[..pivot]),
    };
    if summarized.is_empty() {
        return Err(CompactError::NotEnoughMessages);
    }
    Ok((summarized.to_vec(), kept.to_vec()))
}

/// 把请求快照与摘要段渲染成模型输入：系统提示词归指令消息，消息转录单独成用户消息，
/// 避免把不可信的会话正文提升进系统角色。
#[cfg(test)]
pub fn build_messages(
    system_prompt: &[String],
    summarized: &[Message],
    instructions: Option<&str>,
    direction: Option<CompactDirection>,
) -> (String, String) {
    render(system_prompt, summarized, None, instructions, direction)
}

/// 与 `build_messages` 相同，但在 `marker` 指向的消息前插入“待摘要段开始”标记。
pub fn build_messages_with_marker(
    system_prompt: &[String],
    messages: &[Message],
    marker: Option<usize>,
    instructions: Option<&str>,
    direction: Option<CompactDirection>,
) -> (String, String) {
    render(system_prompt, messages, marker, instructions, direction)
}

/// PTL 两阶段恢复：第一次裁历史 tool_result 正文，第二次移出当前轮。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RecoveryPhase {
    TrimToolResults,
    DropCurrentTurn,
}

/// 按恢复阶段重建模型输入；无法再裁剪时返回 `None`，由引擎落 `PromptTooLong`。
pub fn build_recovery_messages(
    system_prompt: &[String],
    prompt_messages: &[Message],
    marker: Option<usize>,
    instructions: Option<&str>,
    direction: Option<CompactDirection>,
    phase: RecoveryPhase,
) -> Option<(String, String)> {
    let (recovered, marker) = match phase {
        RecoveryPhase::TrimToolResults => {
            let (recovered, changed) = trim_historical_tool_results(prompt_messages, 2);
            // 一阶段没有任何可裁内容时不再重发同一提示词，直接落 PTL。
            if !changed {
                return None;
            }
            (recovered, marker)
        }
        RecoveryPhase::DropCurrentTurn => {
            let recovered = drop_current_turn(prompt_messages)?;
            (
                recovered.clone(),
                marker.filter(|index| *index < recovered.len()),
            )
        }
    };
    if recovered.len() < 2 {
        return None;
    }
    Some(render(
        system_prompt,
        &recovered,
        marker,
        instructions,
        direction,
    ))
}

/// 单条请求的转录上限；低于 provider 的 256 KiB 请求体上限，留出提示词余量。
const MAX_TRANSCRIPT_BYTES: usize = 180_000;
const TRUNCATION_MARKER: &str = "\n[... transcript truncated to fit the model request ...]\n";

fn render(
    system_prompt: &[String],
    messages: &[Message],
    marker: Option<usize>,
    instructions: Option<&str>,
    direction: Option<CompactDirection>,
) -> (String, String) {
    let mut prompt = match direction {
        Some(direction) => partial_compact_prompt(direction, instructions),
        None => full_compact_prompt(instructions),
    };
    if !system_prompt.is_empty() {
        prompt.push_str("Session system prompt:\n");
        prompt.push_str(&system_prompt.join("\n"));
        prompt.push_str("\n\n");
    }
    let mut transcript = String::new();
    for (index, message) in messages.iter().enumerate() {
        if marker == Some(index) {
            transcript.push_str("[recent messages to summarize start here]\n");
        }
        transcript.push_str(&message_text(message));
        transcript.push('\n');
    }
    (prompt, truncate_transcript(transcript))
}

fn truncate_transcript(transcript: String) -> String {
    if transcript.len() <= MAX_TRANSCRIPT_BYTES {
        return transcript;
    }
    let payload = MAX_TRANSCRIPT_BYTES.saturating_sub(TRUNCATION_MARKER.len());
    let head_end = floor_char_boundary(&transcript, payload / 2);
    let tail_start = ceil_char_boundary(&transcript, transcript.len() - (payload / 2));
    let mut truncated = String::with_capacity(MAX_TRANSCRIPT_BYTES);
    truncated.push_str(&transcript[..head_end]);
    truncated.push_str(TRUNCATION_MARKER);
    truncated.push_str(&transcript[tail_start..]);
    truncated
}

fn floor_char_boundary(text: &str, index: usize) -> usize {
    let mut index = index.min(text.len());
    while index > 0 && !text.is_char_boundary(index) {
        index -= 1;
    }
    index
}

fn ceil_char_boundary(text: &str, index: usize) -> usize {
    let mut index = index.min(text.len());
    while index < text.len() && !text.is_char_boundary(index) {
        index += 1;
    }
    index
}

/// 把最近 `protect` 条工具结果之前的历史正文替换为占位文本，保留结构与错误标记。
fn trim_historical_tool_results(messages: &[Message], protect: usize) -> (Vec<Message>, bool) {
    let tool_result_indices: Vec<usize> = messages
        .iter()
        .enumerate()
        .filter(|(_, message)| {
            message
                .content
                .iter()
                .any(|block| matches!(block, MessageBlock::ToolResult { .. }))
        })
        .map(|(index, _)| index)
        .collect();
    let keep_from = tool_result_indices.len().saturating_sub(protect);
    let trimmed: Vec<usize> = tool_result_indices[..keep_from].to_vec();
    let changed = !trimmed.is_empty();
    let messages = messages
        .iter()
        .enumerate()
        .map(|(index, message)| {
            if !trimmed.contains(&index) {
                return message.clone();
            }
            let mut message = message.clone();
            message.content = message
                .content
                .iter()
                .map(|block| match block {
                    MessageBlock::ToolResult {
                        tool_use_id,
                        is_error,
                        ..
                    } => MessageBlock::ToolResult {
                        tool_use_id: tool_use_id.clone(),
                        content: serde_json::Value::String(
                            "[tool_result content omitted to fit the prompt]".to_owned(),
                        ),
                        is_error: *is_error,
                    },
                    other => other.clone(),
                })
                .collect();
            message
        })
        .collect();
    (messages, changed)
}

/// 移出当前轮：截断到最后一条用户消息之前；没有用户消息或剩余不足两条时放弃。
fn drop_current_turn(messages: &[Message]) -> Option<Vec<Message>> {
    let last_user = messages
        .iter()
        .rposition(|message| matches!(message.role, MessageRole::User))?;
    let kept = messages[..last_user].to_vec();
    (kept.len() >= 2).then_some(kept)
}

fn message_text(message: &Message) -> String {
    let role = match message.role {
        MessageRole::System => "system",
        MessageRole::User => "user",
        MessageRole::Assistant => "assistant",
        MessageRole::Tool => "tool",
    };
    // 边界消息属于历史结构，不进入摘要正文。
    if matches!(
        message.kind,
        MessageKind::CompactBoundary | MessageKind::RevertBoundary
    ) {
        return String::new();
    }
    let mut text = format!("[{role}]");
    for block in &message.content {
        match block {
            MessageBlock::Text(value) => {
                text.push(' ');
                text.push_str(value);
            }
            MessageBlock::Thinking(value) => {
                text.push_str(" [thinking] ");
                text.push_str(value);
            }
            MessageBlock::ToolUse { name, input, .. } => {
                text.push_str(&format!(" [tool_use {name}] {input}"));
            }
            MessageBlock::ToolResult {
                content, is_error, ..
            } => {
                text.push_str(&format!(" [tool_result error={is_error}] {content}"));
            }
            MessageBlock::Image(_) => text.push_str(" [image]"),
            MessageBlock::Document(_) => text.push_str(" [document]"),
            MessageBlock::Attachment(_) => text.push_str(" [attachment]"),
            MessageBlock::Extension(_) => text.push_str(" [extension]"),
        }
    }
    text
}
