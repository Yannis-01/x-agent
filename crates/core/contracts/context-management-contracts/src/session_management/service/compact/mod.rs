//! compact 域的 Cordis 声明。

#[allow(clippy::module_inception, reason = "插件模块与所属子域同名")]
pub mod compact;
#[path = "compact-auto/mod.rs"]
pub mod compact_auto;
#[path = "compact-history-prune/mod.rs"]
pub mod compact_history_prune;
#[path = "compact-llm/mod.rs"]
pub mod compact_llm;
#[path = "compact-prepare/mod.rs"]
pub mod compact_prepare;
#[path = "compact-range/mod.rs"]
pub mod compact_range;
#[path = "compact-reactive/mod.rs"]
pub mod compact_reactive;

pub use compact::*;
pub use compact_auto::CompactAutoService;
pub use compact_history_prune::CompactHistoryPruneService;
pub use compact_llm::CompactLlmService;
pub use compact_prepare::CompactPrepareService;
pub use compact_range::CompactRangeService;
pub use compact_reactive::CompactReactiveService;
