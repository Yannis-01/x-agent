use context_management_contracts::session_management::context::context_prompt_llm::ContextPromptLlmApi;
use context_management_contracts::session_management::context::context_prompt_llm::PromptLlmError;
use std::collections::HashMap;
use std::sync::{Arc, Mutex};

/// 模型提示词映射的进程内注册表：按模型 ID 保存提示词，重复注册被拒绝。
#[derive(Default, Clone)]
pub struct ContextPromptLlm {
    prompts: Arc<Mutex<HashMap<String, String>>>,
}

impl ContextPromptLlmApi for ContextPromptLlm {
    fn register_model_prompt(&self, model_id: &str, prompt: String) -> Result<(), PromptLlmError> {
        let mut prompts = self
            .prompts
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if prompts.contains_key(model_id) {
            return Err(PromptLlmError::AlreadyRegistered(model_id.to_string()));
        }
        prompts.insert(model_id.to_string(), prompt);
        Ok(())
    }

    fn get_model_prompt(&self, model_id: &str) -> Result<String, PromptLlmError> {
        // 契约约定：模型未注册时返回默认提示词；内置默认模板由 prompt-system 提供，此处为空串占位。
        Ok(self
            .prompts
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .get(model_id)
            .cloned()
            .unwrap_or_default())
    }
}
