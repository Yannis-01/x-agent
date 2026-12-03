//! context-prompt-suggestion 的Cordis 服务句柄。

use crate::context::context_prompt_suggestion::ContextPromptSuggestionApi;
use cordis_rs::Service;

pub struct ContextPromptSuggestionService {
    pub api: Box<dyn ContextPromptSuggestionApi>,
}

impl Service for ContextPromptSuggestionService {
    const NAME: &'static str = "codeagent.context.prompt-suggestion";
}
