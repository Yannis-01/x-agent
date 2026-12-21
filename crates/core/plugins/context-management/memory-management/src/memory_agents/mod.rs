//! Agent memory plugin.
//!
//! Resolves user/project/local agent memory scopes, injects memory tools and
//! first-turn prompts, initializes user-scope project snapshots and exposes
//! teammate inheritance helpers.
//!
//! TODO(memory-phase2-external: AR-AGM-SN01..SN05 — agentloader/subagent/
//! agent-runtime contracts expose no definition load hook or snapshot component;
//! snapshot functions are owned by agent-runtime (agent-memory-snapshot.ts).
//! Current workaround: this plugin holds `AgentMemorySnapshotPort` and a default
//! implementation with three-state checks/initialization. Unblock by adding the
//! load hook and snapshot port to agentloader/agent-runtime contracts and wiring
//! custom-agent loading to `initialize_agent_memory_snapshots`.)
//! TODO(memory-phase2-external: AR-AGM-T01/T03 — pane teammate spawn env
//! forwarding lives in agent-team/subagent spawn paths; this plugin exports
//! `TEAMMATE_INHERITED_ENV`, `inherited_spawn_env` and canonical-git-root
//! auto-memory resolution. Current workaround: helpers are available for
//! callers but host spawn paths are outside context-management. Unblock by
//! forwarding `CODEAGENT3_REMOTE_MEMORY_DIR` in agent-team/subagent spawn.)
//! TODO(memory-phase2-external: AR-AGM-S01..S04 — custom-agent definition
//! loading and subagent system-prompt closure wiring lie in subagent/
//! agent-runtime; this plugin provides `inject_memory_tools`,
//! `create_system_prompt_getter` and `MemoryAgents::build_system_prompt`.
//! Current workaround: callers invoke these APIs explicitly; subagents are not
//! automatically injected. Unblock by wiring the custom-agent loader and
//! system-prompt closure to these APIs.)

pub(crate) mod agents;
pub(crate) mod config;
pub(crate) mod env_access;
pub(crate) mod inherit;
pub(crate) mod path;
pub(crate) mod prompt;
pub(crate) mod snapshot;

pub use crate::descriptor::{DESCRIPTOR, PLUGIN_ID};
pub use crate::plugin::memory_agents::{
    AGENT_MEMORY_SECTION_NAME, AGENT_MEMORY_SECTION_PRIORITY, MemoryAgentsPlugin,
};
pub use crate::plugin::{Activation, Factory};
pub use agents::{
    MemoryAgents, MemoryAgentsEventEmitter, NoopMemoryAgentsEventEmitter,
    create_system_prompt_getter,
};
pub use config::MemoryAgentsConfig;
pub use inherit::{
    TEAMMATE_INHERITED_ENV, inherited_spawn_env, inherited_spawn_env_with, resolve_auto_memory_dir,
};
pub use path::{canonical_git_root, normalize_path, sanitize_agent_type_for_path, sanitize_path};
pub use snapshot::{AgentMemorySnapshotPort, initialized_agent_memory_snapshots};
