//! LLM 摘要引擎的空桩。挂载时只发布服务声明，引擎由实际实现注册。

mod compact_llm;

pub use crate::plugin::codeagent::compact_llm::CompactLlmPlugin;
pub use compact_llm::CompactLlm;
