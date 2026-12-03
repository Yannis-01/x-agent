//! context-prompt-optimize 的Cordis 服务句柄。

use crate::context::context_prompt_optimize::ContextPromptOptimizeApi;
use cordis_rs::Service;

pub struct ContextPromptOptimizeService {
    pub api: Box<dyn ContextPromptOptimizeApi>,
}

impl Service for ContextPromptOptimizeService {
    const NAME: &'static str = "codeagent.context.prompt-optimize";
}
