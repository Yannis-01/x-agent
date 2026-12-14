//! 区间压缩的系统提示词 guidance 段：告诉模型消息 id 标签与 `range-compress` 的用法。
//!
//! 段落由 `context-prompt` 的 `register_section` 注册：只有区间压缩开启时才注册，关闭时模型
//! 完全看不到该能力（设计稿 `compressRangeEnabled` 的可见性约束）。

use std::sync::Arc;

use context_management_contracts::context::context_prompt::PromptSection;

/// 段落名：注销时按句柄撤销，名字只用于诊断。
pub(crate) const GUIDANCE_SECTION_NAME: &str = "compress_range_guidance";

/// 段落优先级：排在产品前言与运行框架之后、环境信息之前。
const GUIDANCE_SECTION_PRIORITY: u32 = 50;

/// guidance 正文。
pub(crate) const GUIDANCE: &str = "# Message references and range compression\n\
Every user and assistant message ends with a `<message-id>msg-N</message-id>` tag. The tag is the stable \
reference to that message. When older messages no longer need to be verbatim in context, call the \
`range-compress` tool with one or more contiguous ranges of message ids and a summary. The ranges are \
replaced by your summary and the original messages are removed from the conversation, so keep every fact \
later work depends on. Ranges must not overlap, must not split a tool call from its result, and must end \
before the current turn.";

/// 构造 guidance 段。
pub(crate) fn guidance_section() -> PromptSection {
    PromptSection {
        name: GUIDANCE_SECTION_NAME.to_owned(),
        priority: GUIDANCE_SECTION_PRIORITY,
        cache_break: false,
        get_prompt: Arc::new(|_opts| GUIDANCE.to_owned()),
    }
}
