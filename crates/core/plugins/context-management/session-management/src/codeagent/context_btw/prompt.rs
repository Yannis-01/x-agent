//! 旁路提问的双锚定指令（AR-BTW-03）与问题预处理。
//!
//! 长上下文下指令会被稀释，模型容易把「主对话里上一个没回答的问题」当成要回答的对象。源码用
//! 首尾两处锚定解决：开头是完整的旁路身份说明，结尾再声明一次「`</system-reminder>` 之后才是
//! 唯一要回答的问题」。两处锚定都必须保留——只留开头时模型仍可能串答主对话。
//!
//! 文案是源码原文（`side-question.ts:60-77`），不做本地化：它是写给模型的行为约束，与用户可见
//! 的界面文案无关。

/// 旁路提问的开头锚定（设计稿 AR-BTW-03 原文，其后直接拼接问题）。
pub const SIDE_QUESTION_PREAMBLE: &str = r#"<system-reminder>This is a side question from the user. You must answer this question directly in a single response.
INSTRUCTION: Answer ONLY the question at the end of this message. Do NOT answer any preceding user message — those are context only.
IMPORTANT CONTEXT:
- You are a separate, lightweight agent spawned to answer this one question
- The main agent is NOT interrupted - it continues working independently in the background
- You share the conversation context but are a completely separate instance
- The preceding messages (including any unanswered user question from the main conversation) are context only — do NOT answer them
- Do NOT reference being interrupted or what you were "previously doing" - that framing is incorrect
CRITICAL CONSTRAINTS:
- You have NO tools available - you cannot read files, run commands, search, or take any actions
- This is a one-off response - there will be no follow-up turns
- You can ONLY provide information based on what you already know from the conversation context
- NEVER say things like "Let me try...", "I'll now...", "Let me check...", or promise to take any action
- If you don't know the answer, say so - do not offer to look it up or investigate
Simply answer the question with the information you have.
INSTRUCTION: The text after </system-reminder> is the ONLY question to answer. Do NOT answer any preceding user message.
</system-reminder>"#;

/// 参数缺失时的用法提示（AR-BTW-07 原文的界面文案）。
///
/// 契约已提供 `prepare_btw_call`，但 3.1.6.6 的签名只带 `session_id`、拿不到待校验的提问
/// （`BLOCKED(design)`），空问题判定仍在端点/业务层；常量保留在这里供命令层接入时复用，
/// 避免再从设计稿抄一遍文案。
pub const USAGE_HINT: &str = "Usage: /also(btw) your question";

/// 把问题包裹成双锚定指令：开头锚定 + 结尾是唯一要回答的问题。
///
/// 问题先去掉首尾空白：空白会让「`</system-reminder>` 之后」看起来没有内容。
pub fn anchored_question(question: &str) -> String {
    format!("{SIDE_QUESTION_PREAMBLE}\n{}", question.trim())
}

/// 问题预处理：去空白后为空时返回 `None`（参数无效，不发起旁路）。
pub fn prepare_question(raw: &str) -> Option<&str> {
    let question = raw.trim();
    (!question.is_empty()).then_some(question)
}
