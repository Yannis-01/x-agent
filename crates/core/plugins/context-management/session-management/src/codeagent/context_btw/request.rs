//! 旁路请求的构造与回复解包。
//!
//! 请求形状决定两件事：**能不能命中前缀缓存**，以及**有没有副作用**。
//!
//! - 前缀：`system`（系统提示段，含缓存标记）与 `messages` 原样取自请求快照，只把「进行中的
//!   assistant 消息」剥掉、在末尾追加一条包裹了双锚定指令的用户消息。段序与标记不变是命中
//!   缓存的前提。
//! - 副作用：工具清单恒为空（AR-BTW-04 的 deny-all）、单次尝试（`maxTurns=1`）、
//!   `skip_cache_write` 为真（不产出供后续请求共享的后缀，AR-BTW-05）。旁路不写主对话转录，
//!   这一条由调用方不落库保证（本模块不接触 session 写入）。
//!
//! `TODO(ar-btw-02)`：设计稿按 `stop_reason === null` 判定「进行中」的 assistant 消息，而
//! `AdapterMessage` 不携带 `stop_reason`。这里按「没有任何正文且没有工具调用」判定（只有思考块
//! 或空正文的消息），这是投影层能给出的最接近口径；`RequestContext` 的投影已经丢弃了压缩边界
//! 消息与空消息，因此「压缩边界之后」这一半不需要再处理。

use std::num::NonZeroU32;
use std::time::{Duration, Instant};

use context_management_contracts::context::RequestContext;
use context_management_contracts::context::context_token_meter::NormalizedTokenUsage;
use core_contracts::{CancellationToken, ModelUsage};
use model_access_contracts::inference::{
    AdapterCall, AdapterMessage, CallBudget, CallControls, CallMetadata, CallPurpose, ContentBlock,
    MessageContent, ModelTargetOptions, PrepareCallOptions, Role,
};

use super::prompt::anchored_question;

/// 旁路请求在宿主侧登记的查询来源标签。
pub const QUERY_SOURCE: &str = "side_question";

/// 模型违规调工具时的提示文案（设计稿原文，`<name>` 替换为实际工具名）。
pub const REPLY_TOOL_ATTEMPT: &str = "The model tried to call <name> instead of answering directly. \
     Try rephrasing or ask in the main conversation.";

/// 一次旁路请求的完整载荷：消息与系统段在 [`AdapterCall`]，生成控制项在 [`PrepareCallOptions`]。
pub struct SideQuestionCall {
    pub call: AdapterCall,
    pub options: PrepareCallOptions,
}

/// 终态内容的解包结果。
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum ReplyExtract {
    /// 有可用正文（多条文本块按序拼接）。
    Text(String),
    /// 没有正文但模型试图调工具：携带工具名，本轮终止。
    ToolAttempt(String),
    /// 没有任何可用内容（只有思考块，或正文全为空白）。
    Empty,
}

/// 从终态内容里取回答正文。
///
/// 思考块不参与拼接：设计稿记录过一个历史缺陷——思考块独立成消息时曾误报「无回复」，正确做法
/// 是展平全部内容块后只拼文本块。这里对「思考块与文本块混排」天然免疫。
pub fn extract_reply(blocks: &[ContentBlock]) -> ReplyExtract {
    let mut text = String::new();
    let mut tool = None;
    for block in blocks {
        match block {
            ContentBlock::Text { text: chunk, .. } => text.push_str(chunk),
            ContentBlock::ToolUse { name, .. } => tool = Some(name.clone()),
            _ => {}
        }
    }
    let text = text.trim();
    if !text.is_empty() {
        return ReplyExtract::Text(text.to_owned());
    }
    tool.map_or(ReplyExtract::Empty, ReplyExtract::ToolAttempt)
}

/// 模型试图调工具时返回给用户的文案。
pub fn tool_attempt_reply(tool_name: &str) -> String {
    REPLY_TOOL_ATTEMPT.replace("<name>", tool_name)
}

/// 剥离末尾「进行中」的 assistant 消息（AR-BTW-02）。
///
/// 只剥末尾连续的、没有任何正文与工具调用的 assistant 消息：中间的空 assistant 消息不动，避免
/// 改写历史段序破坏前缀缓存。
pub fn strip_in_progress_assistant(messages: &[AdapterMessage]) -> Vec<AdapterMessage> {
    let mut messages = messages.to_vec();
    while messages
        .last()
        .is_some_and(is_in_progress_assistant_message)
    {
        messages.pop();
    }
    // 末尾仍有未配对的工具调用：它要么正在执行（上下文已按阶段剔除，这里兜底），要么是
    // 结果丢失但未回填的调用。旁路提问不需要它，截断到该调用之前。
    strip_unpaired_tool_exchange(&mut messages);
    messages
}

/// 从最后一条 assistant 消息起，若其中的工具调用没有后续结果，截断这条消息及其后的内容。
fn strip_unpaired_tool_exchange(messages: &mut Vec<AdapterMessage>) {
    let Some(index) = messages
        .iter()
        .rposition(|message| message.role == Role::Assistant)
    else {
        return;
    };
    let MessageContent::Blocks(blocks) = &messages[index].content else {
        return;
    };
    let unpaired = blocks.iter().any(|block| match block {
        ContentBlock::ToolUse { id, .. } => !has_tool_result_after(messages, index, id),
        _ => false,
    });
    if unpaired {
        messages.truncate(index);
    }
}

/// 指定消息之后是否有该调用的结果。
fn has_tool_result_after(messages: &[AdapterMessage], index: usize, id: &str) -> bool {
    messages[index + 1..]
        .iter()
        .any(|message| match &message.content {
            MessageContent::Blocks(blocks) => blocks.iter().any(|block| {
                matches!(
                    block,
                    ContentBlock::ToolResult { tool_use_id, .. } if tool_use_id == id
                )
            }),
            MessageContent::Text(_) => false,
        })
}

/// 一条消息是否是「进行中」的 assistant 消息：没有正文、也没有工具调用。
fn is_in_progress_assistant_message(message: &AdapterMessage) -> bool {
    if message.role != Role::Assistant {
        return false;
    }
    match &message.content {
        MessageContent::Text(text) => text.trim().is_empty(),
        MessageContent::Blocks(blocks) => !blocks.iter().any(block_is_visible),
    }
}

/// 内容块是否承载可见信息：正文非空，或存在工具调用。
fn block_is_visible(block: &ContentBlock) -> bool {
    match block {
        ContentBlock::Text { text, .. } => !text.trim().is_empty(),
        ContentBlock::ToolUse { .. } => true,
        _ => false,
    }
}

/// 构造一次旁路请求：复用前缀、剥进行中消息、末尾追加双锚定问题、deny-all 工具。
///
/// `trace_id` 同时作为请求标识与追踪标识写进元数据，便于把旁路请求与它所属的界面操作对上。
pub fn side_question_call(
    request: &RequestContext,
    question: &str,
    trace_id: String,
    signal: CancellationToken,
    timeout: Duration,
) -> SideQuestionCall {
    let mut messages = strip_in_progress_assistant(&request.messages);
    messages.push(AdapterMessage {
        role: Role::User,
        content: MessageContent::Text(anchored_question(question)),
    });
    let mut metadata = CallMetadata::default();
    metadata.query_source = Some(QUERY_SOURCE.to_owned());
    metadata.trace_id = Some(trace_id);
    let mut controls = CallControls::default();
    // 请求提示缓存以复用主对话前缀；本调用自身不产出供后续请求共享的后缀（AR-BTW-05）。
    // `TODO(ar-btw-05)`：thinkingConfig 应继承主线程（属缓存键的一部分），请求快照不携带它，
    // 这里显式不设置，按「不覆盖」处理。
    controls.enable_prompt_caching = Some(true);
    controls.skip_cache_write = Some(true);
    SideQuestionCall {
        options: PrepareCallOptions {
            target: Some(model_target(&request.model)),
            controls: Some(controls),
        },
        call: AdapterCall {
            messages,
            system: request.system.clone(),
            // deny-all：旁路 agent 没有任何工具（AR-BTW-04）。
            tools: Vec::new(),
            metadata,
            purpose: CallPurpose::Auxiliary,
            // 单轮：只允许一次尝试，超出即终态（设计稿的 maxTurns=1）。
            budget: Some(CallBudget {
                max_attempts: NonZeroU32::MIN,
                deadline: Instant::now() + timeout,
            }),
            task_budget: None,
            signal,
        },
    }
}

/// 模型目标：有 provider 前缀时限定路由，否则按模型 ID 在作用域内解析。
fn model_target(model: &core_contracts::ModelRef) -> ModelTargetOptions {
    ModelTargetOptions {
        route: model
            .provider_id
            .clone()
            .filter(|provider_id| !provider_id.is_empty()),
        model_id: Some(model.model_id.clone()),
    }
}

/// Provider 用量 → 契约的规范化用量。
///
/// 缓存命中数在 `ModelUsage` 里是输入 token 的子集（`cached_input_tokens`），对应契约的
/// `cache_read_input_tokens`。
pub fn to_normalized_token_usage(usage: ModelUsage) -> NormalizedTokenUsage {
    NormalizedTokenUsage {
        input_tokens: usage.input_tokens,
        output_tokens: usage.output_tokens,
        // `TODO(usage)`：`ModelUsage` 不区分缓存写入，上游未回传该字段。
        cache_creation_input_tokens: 0,
        cache_read_input_tokens: usage.cached_input_tokens,
    }
}
