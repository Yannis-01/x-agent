//! compact 域的插件契约。

#[allow(clippy::module_inception, reason = "插件模块与所属子域同名")]
pub mod compact;
#[path = "compact-auto/mod.rs"]
pub mod compact_auto;
#[path = "compact-history-prune/mod.rs"]
pub mod compact_history_prune;
#[path = "compact-prepare/mod.rs"]
pub mod compact_prepare;
#[path = "compact-range/mod.rs"]
pub mod compact_range;

pub use compact::*;
pub use compact_auto::{
    OnTokenWarningStateChanged, TokenWarningState, TokenWarningStateChangedArgs,
};
pub use compact_history_prune::{HistoryPruneResult, HistoryPruneStage};
pub use compact_prepare::{PrefixFingerprint, PreparedLease};
pub use compact_range::RangeSpec;

pub const PLUGIN_NAMES: &[&str] = &[
    "compact",
    "compact-auto",
    "compact-llm",
    "compact-prepare",
    "compact-reactive",
    "compact-history-prune",
    "compact-range",
];
