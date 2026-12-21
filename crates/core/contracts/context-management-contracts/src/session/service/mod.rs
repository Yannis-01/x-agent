//! Core-local session service slots.

pub use context_management_external_contracts::session::service::*;

#[path = "../../service/file-backup/mod.rs"]
pub mod file_backup;
#[path = "../../service/message-notification/mod.rs"]
pub mod message_notification;
#[path = "../../service/session-active/mod.rs"]
pub mod session_active;
#[path = "../../service/session-archive/mod.rs"]
pub mod session_archive;
#[path = "../../service/session-fork/mod.rs"]
pub mod session_fork;
#[path = "../../service/session-get/mod.rs"]
pub mod session_get;
#[path = "../../service/session-history/mod.rs"]
pub mod session_history;
#[path = "../../service/session-media/mod.rs"]
pub mod session_media;
#[path = "../../service/session-meta/mod.rs"]
pub mod session_meta;
#[path = "../../service/session-meta-cwd/mod.rs"]
pub mod session_meta_cwd;
#[path = "../../service/session-meta-tag/mod.rs"]
pub mod session_meta_tag;
#[path = "../../service/session-meta-title/mod.rs"]
pub mod session_meta_title;
#[path = "../../service/session-revert/mod.rs"]
pub mod session_revert;
#[path = "../../service/session-view-log/mod.rs"]
pub mod session_view_log;
#[path = "../../service/session-worktree/mod.rs"]
pub mod session_worktree;

pub use file_backup::FileBackupService;
pub use message_notification::{MessageBodyUpdatedEvent, MessageTextPartEvent};
pub use session_active::{
    ActiveSession, ActiveSessionChanged, ActiveSessionChangedEvent, ActiveSessionService,
};
pub use session_archive::SessionArchiveService;
pub use session_fork::SessionForkService;
pub use session_get::SessionInfoGetEvent;
pub use session_history::SessionHistoryService;
pub use session_media::SessionMediaService;
pub use session_meta::SessionMetaService;
pub use session_meta_cwd::SessionMetaCwdService;
pub use session_meta_tag::SessionMetaTagService;
pub use session_meta_title::SessionMetaTitleService;
pub use session_revert::SessionRevertService;
pub use session_view_log::{
    SessionViewLog, SessionViewLogApi, SessionViewLogService, SessionViewSlot,
};
pub use session_worktree::{
    SessionWorktreeEnterEvent, SessionWorktreeExitEvent, SessionWorktreeService,
};
