use context_management_contracts::session_management::context::context_prompt_optimize::ContextPromptOptimizeApi;
use context_management_contracts::session_management::context::context_prompt_optimize::OptimizeError;

/// 空实现桩：尚未接入的实现返回明确的不可用错误，不 panic。
#[derive(Debug, Default, Clone, Copy)]
pub struct ContextPromptOptimize;

impl ContextPromptOptimizeApi for ContextPromptOptimize {
    fn optimize_prompt(
        &self,
        _prompt: &str,
        _conversation_context: Option<&str>,
    ) -> Result<String, OptimizeError> {
        Err(OptimizeError::Api {
            message: Some("prompt optimization is not implemented".to_string()),
        })
    }
}
