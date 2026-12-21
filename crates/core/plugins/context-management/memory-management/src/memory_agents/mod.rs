//! Agent memory plugin.
//!
//! Resolves user/project/local agent memory scopes, injects memory tools and
//! first-turn prompts, initializes user-scope project snapshots and exposes
//! teammate inheritance helpers.
//!
//! Snapshot initialization (AR-AGM-SN01..SN05) is invoked by custom-agent loading
//! in `subagent` and `session-controller` through `MemoryAgentsService`.
//! Teammate spawn environment (AR-AGM-T01/T03): in-process teammates share the
//! process environment, and agent-team currently implements only in-process
//! teammates (no split-pane member host is wired). This plugin exports
//! `TEAMMATE_INHERITED_ENV`, `inherited_spawn_env` and canonical-git-root
//! auto-memory resolution, and `agent-team` forwards inherited environment pairs
//! through its pane launch spec helper.
//! Custom-agent loading in `subagent` and `session-controller` wires
//! `initialize_agent_memory_snapshots`, `inject_memory_tools` and
//! `build_system_prompt` (AR-AGM-S01..S04).

pub(crate) mod agents;
pub(crate) mod config;
pub(crate) mod env_access;
pub(crate) mod inherit;
pub(crate) mod path;
pub(crate) mod prompt;
pub(crate) mod snapshot;

pub use crate::descriptor::{DESCRIPTOR, PLUGIN_ID};
pub use crate::plugin::memory_agents::{ATTACHMENT_AGENT_MEMORY, MemoryAgentsPlugin};
pub use crate::plugin::{Activation, Factory};
pub use agents::{
    MemoryAgents, MemoryAgentsEventEmitter, NoopMemoryAgentsEventEmitter,
    create_system_prompt_getter,
};
pub use config::{MemoryAgentsConfig, resolve_agents_config};
pub use inherit::{
    TEAMMATE_INHERITED_ENV, inherited_spawn_env, inherited_spawn_env_with, resolve_auto_memory_dir,
};
pub use path::{canonical_git_root, normalize_path, sanitize_agent_type_for_path, sanitize_path};
pub use snapshot::{AgentMemorySnapshotPort, initialized_agent_memory_snapshots};
