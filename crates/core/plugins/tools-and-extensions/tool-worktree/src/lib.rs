//! `tool_worktree` L2 plugin: registers `EnterWorktree` and `ExitWorktree` tools
//! on `ToolRuntimeService` by delegating to `SessionWorktreeService`.

extern crate self as codeagent_plugin_tool_worktree;

mod descriptor;
pub mod plugin;
pub mod tools;

pub use descriptor::{DESCRIPTOR, PLUGIN_ID};
pub use plugin::{
    Activation, Factory, WorktreeToolConfig, WorktreeToolPlugin, WorktreeToolService,
};
pub use tools::{ENTER_WORKTREE_TOOL_NAME, EXIT_WORKTREE_TOOL_NAME, WorktreeTools};
