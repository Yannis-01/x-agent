//! Stateless Git & Worktree primitive contracts and Cordis `Service` slot.

mod diff;
pub mod model;
pub mod services;
pub mod slug;

pub use diff::*;
pub use model::*;
pub use services::{GitFuture, GitProvider, GitService};
pub use slug::{
    AGENT_SLUG_PREFIX, MAX_SLUG_INPUT_LEN, MAX_SLUG_LEN, WF_SLUG_PREFIX, branch_name_for_slug,
    build_agent_worktree_slug, build_workflow_worktree_slug, is_whitelisted_cleanup_slug,
    is_whitelisted_worktree_path, normalize_workflow_slug, retry_slug, validate_input_slug,
    validate_product_slug, worktree_path_for,
};
