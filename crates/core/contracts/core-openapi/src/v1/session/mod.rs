mod session_create;
pub use session_create::SESSION_CREATE;
mod session_list;
pub use session_list::SESSION_LIST;
mod session_status;
pub use session_status::SESSION_STATUS;
mod session_get;
pub use session_get::SESSION_GET;
mod session_update;
pub use session_update::SESSION_UPDATE;
mod session_delete;
pub use session_delete::SESSION_DELETE;
mod session_files;
pub use session_files::SESSION_FILES;
mod session_children;
pub use session_children::SESSION_CHILDREN;
mod session_messages;
pub use session_messages::SESSION_MESSAGES;
mod session_command;
pub use session_command::SESSION_COMMAND;
mod session_fork;
pub use session_fork::SESSION_FORK;
mod session_diff;
pub use session_diff::SESSION_DIFF;
mod session_turn_diffs;
pub use session_turn_diffs::SESSION_TURN_DIFFS;
mod session_turn_diff_summary;
pub use session_turn_diff_summary::SESSION_TURN_DIFF_SUMMARY;
mod session_context;
pub use session_context::SESSION_CONTEXT;
mod session_revert;
pub use session_revert::SESSION_REVERT;
mod session_summarize;
pub use session_summarize::SESSION_SUMMARIZE;
pub const CONTRACTS: &[&crate::SdkContract] = &[
    &SESSION_CREATE,
    &SESSION_LIST,
    &SESSION_STATUS,
    &SESSION_GET,
    &SESSION_UPDATE,
    &SESSION_DELETE,
    &SESSION_FILES,
    &SESSION_CHILDREN,
    &SESSION_MESSAGES,
    &SESSION_COMMAND,
    &SESSION_FORK,
    &SESSION_DIFF,
    &SESSION_TURN_DIFFS,
    &SESSION_TURN_DIFF_SUMMARY,
    &SESSION_CONTEXT,
    &SESSION_REVERT,
    &SESSION_SUMMARIZE,
];
