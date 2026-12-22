//! Workspace memory plugin.
//!
//! Discovery, scanning, prompt assembly, write gating, base instruction
//! attachments, per-turn recall prefetch and file management HTTP endpoints
//! for workspace memory.

pub(crate) mod config;
pub(crate) mod detect;
pub(crate) mod discover;
pub(crate) mod env_access;
pub(crate) mod frontmatter;
pub(crate) mod gate;
pub mod http;
pub(crate) mod instructions;
pub(crate) mod recall;
pub(crate) mod scan;
pub(crate) mod settings;
pub(crate) mod workspace;

pub use crate::descriptor::{DESCRIPTOR, PLUGIN_ID};
pub use crate::plugin::memory_workspace::MemoryWorkspacePlugin;
pub use crate::plugin::{Activation, Factory};
pub use config::{
    DirectorySettingsSnapshot, MemorySettings, MemoryWorkspaceConfig, canonical_git_root,
    expand_tilde, git_roots, sanitize_path,
};
pub use detect::{
    detect_session_file_type, is_auto_managed_memory_pattern, is_auto_mem_path,
    is_deletable_memory_path, is_managed_memory_path, is_memory_directory, is_memory_file,
    is_shell_command_targeting_memory, normalize_path,
};
pub use discover::discover_memory_files;
pub use gate::{AutoMemCanUseTool, can_use_tool, create_auto_mem_can_use_tool};
pub use http::HTTP_ROUTES;
pub use instructions::{
    ATTACHMENT_GLOBAL_INSTRUCTIONS, ATTACHMENT_INSTRUCTIONS, InstructionAttachmentSerializer,
    discover_instruction_files,
};
pub use recall::{
    ATTACHMENT_CONDITIONAL_RULES, ATTACHMENT_NESTED_MEMORY, ATTACHMENT_RELEVANT_MEMORIES,
    MAX_RELEVANT_MEMORIES, MAX_SESSION_BYTES, MEMORY_CHAR_BUDGET, MemoryEventEmitter,
    NoopMemoryEventEmitter,
};
pub use scan::{
    FRONTMATTER_MAX_LINES, MAX_ENTRYPOINT_BYTES, MAX_ENTRYPOINT_LINES, MAX_SCAN_FILES,
    MEMORY_SCAN_TIMEOUT_MS, build_memory_index_section, build_memory_lines, build_memory_prompt,
    scan_memory_files, scan_memory_files_with_status, truncate_entrypoint_content,
    validate_memory_index,
};
pub use workspace::MemoryWorkspace;
