//! context-prompt-suggestion 的数据结构与错误类型。

use serde::Serialize;

/// 生成的下一条用户输入建议。
#[derive(Clone, Debug, Serialize)]
pub struct PromptSuggestion {
    /// 经质量过滤的建议文本。
    pub text: String,
    /// 建议变体标识（`user_intent` 或 `stated_intent`）。
    pub prompt_id: Option<String>,
    /// 生成请求 ID，用于遥测关联。
    pub generation_request_id: Option<String>,
}

/// 未能生成建议的原因：门控未过、功能禁用、LLM 失败、结果为空或被过滤、会话状态异常。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, thiserror::Error)]
#[error("suggestion unavailable: {0}")]
pub struct SuggestionError(pub String);
