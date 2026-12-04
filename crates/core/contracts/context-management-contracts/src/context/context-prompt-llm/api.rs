//! 模型系统提示词映射的公共接口。

use crate::context::context_prompt_llm::PromptLlmError;

/// 按模型注册并读取系统提示词。
pub trait ContextPromptLlmApi: Send + Sync {
    /// 为模型注册系统提示词。
    /// # 参数
    /// - `model_id`：模型 ID。
    /// - `prompt`：该模型使用的系统提示词。
    /// # 返回值
    /// 成功返回 `Ok(())`；同一模型重复注册返回 `Err(PromptLlmError::AlreadyRegistered)`，不覆盖先前内容。
    fn register_model_prompt(&self, model_id: &str, prompt: String) -> Result<(), PromptLlmError>;

    /// 读取模型的系统提示词。模型未注册时返回默认提示词。
    /// # 参数
    /// - `model_id`：模型 ID。
    /// # 返回值
    /// 该模型注册的系统提示词；未注册时为默认提示词。
    fn get_model_prompt(&self, model_id: &str) -> Result<String, PromptLlmError>;
}
