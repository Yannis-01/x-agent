//! Deferred tool discovery: `ToolSearch` returns deferred tool schemas and
//! `ExecuteTool` forwards to them after a session-scoped ledger check.
//!
//! The Tool Runtime owns registration, authorization and the explicit session
//! discovery set; this crate owns retrieval and the model-facing pair of tools.

mod descriptor;
pub use descriptor::{DESCRIPTOR, PLUGIN_ID};

pub mod index;
pub mod ledger;
pub mod model;
mod plugin;
pub mod policy;
mod prompt_section;
pub mod tools;

pub use ledger::DiscoveryLedger;
pub use model::{
    DEFAULT_MAX_RESULTS, EXECUTE_TOOL_DESCRIPTION, EXECUTE_TOOL_NAME, EXECUTE_TOOL_SEARCH_HINT,
    MAX_RESULT_SIZE_CHARS, TOOL_SEARCH_DESCRIPTION, TOOL_SEARCH_NAME,
};
pub use plugin::{Activation, DeferredToolsConfig, DeferredToolsPlugin, Factory, register};
pub use policy::EnvToolDeferralPolicy;
pub use tool_deferred_discovery_contracts::ContextWindowReader;
pub use tools::{Tools, execute_tool_definition, tool_search_definition};

mod env_access;
