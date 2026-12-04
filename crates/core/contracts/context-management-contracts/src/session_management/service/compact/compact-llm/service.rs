//! compact-llm 的 Cordis 服务声明。

use cordis_rs::Service;

pub struct CompactLlmService;

impl Service for CompactLlmService {
    const NAME: &'static str = "codeagent.compact.llm";
}
