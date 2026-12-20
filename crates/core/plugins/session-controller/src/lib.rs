//! Session input, abort, status, history and child-session endpoints served by a Cordis plugin on
//! top of the Agent Runtime, plus the project-level prompt history endpoint and its JSONL store.
mod agent_definition;
mod api;
mod descriptor;
mod event;
mod inspector;
mod instance_dispose;
mod plugin;
mod prompt_history;

pub use api::compact::compact_intent;
pub use api::{ABORT_PATH, MAX_PROMPT_BYTES, PROMPT_ASYNC_PATH, shared};
pub use descriptor::{DESCRIPTOR, PLUGIN_ID};
pub use event::SessionStatusEvent;
pub use plugin::{
    Activation, Factory, InspectorConfigPlugin, PromptHistoryConfig, PromptHistoryPlugin,
    SessionControllerPlugin,
};
pub use prompt_history::{DEFAULT_LIMIT, HistoryEntry, MAX_LIMIT, PromptHistory};
