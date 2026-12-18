//! Core-local session plugin contracts.

pub use context_management_external_contracts::session::*;
pub use context_management_external_contracts::transcript;

pub mod message_ext;
pub use message_ext::{
    AttachmentMessageExt, BoundaryMessageExt, ConversationMessageExt, MessageExt, MessageHeadExt,
};

#[path = "file-backup/mod.rs"]
pub mod file_backup;
#[path = "message-notification/mod.rs"]
pub mod message_notification;
#[path = "session-archive/mod.rs"]
pub mod session_archive;
#[path = "session-fork/mod.rs"]
pub mod session_fork;
#[path = "session-history/mod.rs"]
pub mod session_history;
#[path = "session-media/mod.rs"]
pub mod session_media;
#[path = "session-meta/mod.rs"]
pub mod session_meta;
#[path = "session-meta-cwd/mod.rs"]
pub mod session_meta_cwd;
#[path = "session-meta-gitbranch/mod.rs"]
pub mod session_meta_gitbranch;
#[path = "session-meta-tag/mod.rs"]
pub mod session_meta_tag;
#[path = "session-meta-title/mod.rs"]
pub mod session_meta_title;
#[path = "session-revert/mod.rs"]
pub mod session_revert;
#[path = "session-worktree/mod.rs"]
pub mod session_worktree;

pub mod service;

/// 会话的短标识 `slug`：去掉会话 ID 里的 `-` 后取前 8 个字符。
///
/// `core-wire` 的会话结构把 `slug` 声明为必填字符串，但会话没有单独的短名来源，完整 ID 对需要
/// 短标识的调用方又过长。派生规则只有这一份：HTTP 响应与事件载荷都从这里取，避免各端点写出
/// 不同的形状。按字符计数，多字节字符不会被截断。
pub fn session_slug(session_id: &str) -> String {
    session_id.chars().filter(|ch| *ch != '-').take(8).collect()
}
