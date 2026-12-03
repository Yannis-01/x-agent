use context_management_contracts::session_management::context::context_prompt_suggestion::ContextPromptSuggestionApi;
use context_management_contracts::session_management::context::context_prompt_suggestion::{
    PromptSuggestion, SuggestionError,
};
use core_contracts::SessionId;

/// 空实现桩：尚未接入的实现返回明确的不可用错误，不 panic。
#[derive(Debug, Default, Clone, Copy)]
pub struct ContextPromptSuggestion;

impl ContextPromptSuggestionApi for ContextPromptSuggestion {
    fn suggest_next(&self, _session_id: &SessionId) -> Result<PromptSuggestion, SuggestionError> {
        Err(SuggestionError(
            "prompt suggestions are not implemented".to_string(),
        ))
    }
}
