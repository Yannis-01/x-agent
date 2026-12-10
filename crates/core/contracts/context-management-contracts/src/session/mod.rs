//! Core-local session plugin contracts.

pub use context_management_external_contracts::session::*;
pub use context_management_external_contracts::transcript;

#[path = "file-backup/mod.rs"]
pub mod file_backup;
#[path = "session-archive/mod.rs"]
pub mod session_archive;
#[path = "session-fork/mod.rs"]
pub mod session_fork;
#[path = "session-history/mod.rs"]
pub mod session_history;
#[path = "session-meta/mod.rs"]
pub mod session_meta;
#[path = "session-meta-cwd/mod.rs"]
pub mod session_meta_cwd;
#[path = "session-meta-tag/mod.rs"]
pub mod session_meta_tag;
#[path = "session-meta-title/mod.rs"]
pub mod session_meta_title;
#[path = "session-revert/mod.rs"]
pub mod session_revert;
#[path = "session-worktree/mod.rs"]
pub mod session_worktree;

pub mod service;
