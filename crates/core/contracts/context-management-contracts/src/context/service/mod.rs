//! Core-local context service slots.

pub use context_management_external_contracts::context::service::*;

#[path = "../../service/context-adapter/mod.rs"]
pub mod context_adapter;
#[path = "../../service/context-analyze/mod.rs"]
pub mod context_analyze;
#[path = "../../service/context-btw/mod.rs"]
pub mod context_btw;
#[path = "../../service/context-budget/mod.rs"]
pub mod context_budget;
#[path = "../../service/context-dtb/mod.rs"]
pub mod context_dtb;
#[path = "../../service/context-history-prune/mod.rs"]
pub mod context_history_prune;
#[path = "../../service/context-loopdetect/mod.rs"]
pub mod context_loopdetect;
#[path = "../../service/context-persist/mod.rs"]
pub mod context_persist;
#[path = "../../service/context-prompt-llm/mod.rs"]
pub mod context_prompt_llm;
#[path = "../../service/context-prompt-optimize/mod.rs"]
pub mod context_prompt_optimize;
#[path = "../../service/context-prompt-suggestion/mod.rs"]
pub mod context_prompt_suggestion;
#[path = "../../service/context-query/mod.rs"]
pub mod context_query;
#[path = "../../service/context-recap/mod.rs"]
pub mod context_recap;

pub use context_adapter::ContextAdapterService;
pub use context_analyze::{ContextAnalyzeEvent, ContextAnalyzePayload};
pub use context_btw::ContextBtwService;
pub use context_budget::ContextBudgetService;
pub use context_dtb::ContextDtbService;
pub use context_history_prune::ContextHistoryPruneService;
pub use context_loopdetect::ContextLoopdetectService;
pub use context_persist::ContextPersistService;
pub use context_prompt_llm::ContextPromptLlmService;
pub use context_prompt_optimize::ContextPromptOptimizeService;
pub use context_prompt_suggestion::ContextPromptSuggestionService;
pub use context_query::ContextQueryResultEvent;
pub use context_recap::ContextRecapService;
