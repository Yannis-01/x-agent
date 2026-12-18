//! compact-llm 引擎实现与提示词内置模块。

#[allow(clippy::module_inception, reason = "插件模块与所属子域同名")]
pub(crate) mod compact_llm;
pub(crate) mod prompt;
mod timing;

pub use compact_llm::CompactLlm;
pub use timing::{CompactTiming, CompactTimingRecord, DEFAULT_CAPACITY};

pub use crate::plugin::codeagent::compact_llm::CompactLlmPlugin;
