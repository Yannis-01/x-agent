//! 诊断只提取稳定类别，不格式化可能含路径、会话内容或 panic 载荷的错误。
use context_management_contracts::SnapshotCaptureError;
use context_management_contracts::session::{
    MessageWriteError, SessionError, session_history::HistoryError, session_media::MediaError,
    session_meta::MetaError,
};
use context_management_contracts::transcript::transcript::TranscriptError;
use std::io::ErrorKind;

pub(crate) fn join_error_type(error: &tokio::task::JoinError) -> &'static str {
    if error.is_cancelled() {
        "task_cancelled"
    } else {
        "task_panicked"
    }
}

pub(crate) fn io_error_type(error: &std::io::Error) -> &'static str {
    match error.kind() {
        ErrorKind::NotFound => "not_found",
        ErrorKind::PermissionDenied => "permission_denied",
        ErrorKind::AlreadyExists => "already_exists",
        ErrorKind::DirectoryNotEmpty => "directory_not_empty",
        ErrorKind::NotADirectory => "not_a_directory",
        ErrorKind::IsADirectory => "is_a_directory",
        ErrorKind::InvalidInput => "invalid_input",
        ErrorKind::InvalidData => "invalid_data",
        ErrorKind::Interrupted => "interrupted",
        ErrorKind::StorageFull => "storage_full",
        ErrorKind::WriteZero => "write_zero",
        ErrorKind::ReadOnlyFilesystem => "read_only_filesystem",
        ErrorKind::UnexpectedEof => "unexpected_eof",
        _ => "other",
    }
}

pub(crate) fn transcript_error_type(error: &TranscriptError) -> &'static str {
    match error {
        TranscriptError::StaleRevision { .. } => "stale_revision",
        TranscriptError::DeleteFenced { .. } => "delete_fenced",
        TranscriptError::BackendUnavailable { .. } => "backend_unavailable",
        TranscriptError::IoError { .. } => "io",
        TranscriptError::BackendError { .. } => "backend",
    }
}

pub(crate) fn session_error_type(error: &SessionError) -> &'static str {
    match error {
        SessionError::NotFound => "not_found",
        SessionError::InvalidInput(_) => "invalid_input",
        SessionError::AlreadyExists => "already_exists",
        SessionError::StaleRevision { .. } => "stale_revision",
        SessionError::PersistenceDisabled => "persistence_disabled",
        SessionError::PersistenceFenced => "persistence_fenced",
        SessionError::FileAlreadyExists(_) => "file_already_exists",
        SessionError::Transcript(_) => "transcript",
        SessionError::CloseIncomplete(_) => "close_incomplete",
        SessionError::Internal(_) => "internal",
    }
}

pub(crate) fn meta_error_type(error: &MetaError) -> &'static str {
    match error {
        MetaError::Rejected { .. } => "rejected",
        MetaError::Persist { .. } => "persist",
        MetaError::Stale { .. } => "stale",
        MetaError::NotActive { .. } => "not_active",
    }
}

pub(crate) fn snapshot_error_type(error: SnapshotCaptureError) -> &'static str {
    match error {
        SnapshotCaptureError::SessionNotFound => "session_not_found",
        SnapshotCaptureError::UnverifiedHistory => "unverified_history",
        SnapshotCaptureError::Busy => "busy",
        SnapshotCaptureError::Unavailable => "unavailable",
    }
}

pub(crate) fn media_error_type(error: &MediaError) -> &'static str {
    match error {
        MediaError::InvalidSessionId => "invalid_session_id",
        MediaError::InvalidType(_) => "invalid_type",
        MediaError::InvalidPath(_) => "invalid_path",
        MediaError::InvalidId(_) => "invalid_id",
        MediaError::InvalidSubtype(_) => "invalid_subtype",
        MediaError::Corrupted(_) => "corrupted",
        MediaError::NotFound => "not_found",
        MediaError::CacheMiss => "cache_miss",
        MediaError::Rejected(_) => "rejected",
        MediaError::Io { .. } => "io",
    }
}

pub(crate) fn message_write_error_type(error: &MessageWriteError) -> &'static str {
    match error {
        MessageWriteError::SessionNotFound => "session_not_found",
        MessageWriteError::StaleRevision { .. } => "stale_revision",
        MessageWriteError::PersistenceDisabled => "persistence_disabled",
        MessageWriteError::PersistenceFenced => "persistence_fenced",
        MessageWriteError::Transcript(error) => transcript_error_type(error),
        MessageWriteError::Internal(_) => "internal",
    }
}

pub(crate) fn history_error_type(error: &HistoryError) -> &'static str {
    match error {
        HistoryError::Io(_) => "io",
        HistoryError::UnknownService(_) => "unknown_service",
        HistoryError::Service(_, _) => "service",
    }
}
