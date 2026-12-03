//! context-prompt-llm 的数据结构与错误类型。

/// 模型提示词注册与读取的失败原因。
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum PromptLlmError {
    /// 同一模型已注册过提示词；重复注册被拒绝，不覆盖。
    #[error("model prompt already registered for {0}")]
    AlreadyRegistered(String),
}
