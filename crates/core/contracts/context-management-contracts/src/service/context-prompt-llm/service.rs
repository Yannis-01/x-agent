use crate::context::context_prompt_llm::ContextPromptLlmApi;
use cordis_rs::Service;

pub struct ContextPromptLlmService {
    pub api: Box<dyn ContextPromptLlmApi>,
}

impl Service for ContextPromptLlmService {
    const NAME: &'static str = "codeagent.context.prompt-llm";
}
