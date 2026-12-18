//! Core-local context plugin contracts.

pub use context_management_external_contracts::context::*;

#[path = "context-adapter/mod.rs"]
pub mod context_adapter;
#[path = "context-btw/mod.rs"]
pub mod context_btw;
#[path = "context-budget/mod.rs"]
pub mod context_budget;
#[path = "context-dtb/mod.rs"]
pub mod context_dtb;
#[path = "context-history-prune/mod.rs"]
pub mod context_history_prune;
#[path = "context-loopdetect/mod.rs"]
pub mod context_loopdetect;
#[path = "context-persist/mod.rs"]
pub mod context_persist;
#[path = "context-prompt-llm/mod.rs"]
pub mod context_prompt_llm;
#[path = "context-prompt-optimize/mod.rs"]
pub mod context_prompt_optimize;
#[path = "context-prompt-suggestion/mod.rs"]
pub mod context_prompt_suggestion;
#[path = "context-recap/mod.rs"]
pub mod context_recap;
#[path = "context-usage/mod.rs"]
pub mod context_usage;
#[path = "message-adapter/mod.rs"]
pub mod message_adapter;

pub mod service;
pub mod system_prompt_request;
