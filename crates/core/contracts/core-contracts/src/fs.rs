//! Filesystem identities, observations, and operation results shared by Core plugins.

use crate::{CallContext, ErrorCategory, SessionId, SubjectId, WorkspaceId};
use std::{
    error::Error,
    ffi::OsString,
    path::{Path, PathBuf},
    time::SystemTime,
};

/// An identity in the provider's execution world. Local providers use a physical path.
#[derive(Clone, Debug, Eq, Hash, PartialEq)]
pub struct FsTargetKey(PathBuf);

impl FsTargetKey {
    pub fn new(value: impl Into<PathBuf>) -> Self {
        Self(value.into())
    }

    pub fn as_path(&self) -> &Path {
        &self.0
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct FsTarget {
    key: FsTargetKey,
    display_path: PathBuf,
}

impl FsTarget {
    pub fn new(key: FsTargetKey, display_path: PathBuf) -> Self {
        Self { key, display_path }
    }

    pub fn key(&self) -> &FsTargetKey {
        &self.key
    }

    pub fn display_path(&self) -> &Path {
        &self.display_path
    }
}

/// Opaque provider version used to detect a stale observation.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct FsVersion(String);

impl FsVersion {
    pub fn new(token: impl Into<String>) -> Self {
        Self(token.into())
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum FsEntryType {
    File,
    Directory,
    Other,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct FsStat {
    pub version: FsVersion,
    pub kind: FsEntryType,
    pub size: u64,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct FsDirEntry {
    pub name: OsString,
    pub target: FsTarget,
    pub stat: Option<FsStat>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct FsByteRange {
    pub offset: u64,
    pub length: u64,
}

/// The version belongs to the file handle that produced the text.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct FsTextRead {
    pub text: String,
    pub version: FsVersion,
}

/// A closed 1-based line range.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct FsLineRange {
    pub start: u32,
    pub end: u32,
}

impl FsLineRange {
    /// Whether the range is well formed: both bounds at least one and ordered.
    pub fn is_valid(self) -> bool {
        self.start >= 1 && self.start <= self.end
    }

    /// Whether `other` lies inside this range. Both ranges must be valid.
    pub fn contains(self, other: FsLineRange) -> bool {
        self.is_valid() && other.is_valid() && self.start <= other.start && other.end <= self.end
    }
}

/// One page of a text file, cut on line boundaries.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct FsTextSlice {
    pub text: String,
    pub version: FsVersion,
    /// The range actually returned; narrower than requested when truncated or
    /// clamped to the end of the file.
    pub range: FsLineRange,
    pub truncated: bool,
    /// Number of line terminators in the file.
    pub total_lines: u32,
}

/// The read-before-write baseline of one session for one target.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct FsReadState {
    pub version: FsVersion,
    /// SHA-256 of the content the session read.
    pub content_hash: [u8; 32],
    pub mtime: SystemTime,
    /// `None` for a complete view, otherwise the lines the session read.
    pub range: Option<FsLineRange>,
    pub read_at: SystemTime,
}

/// Conditional intents are serialized by the provider's per-target lock, so writers
/// that go through the same provider cannot interleave. A writer outside the
/// provider is detected by a version check immediately before publication; a change
/// that lands between that check and the atomic replacement can still be overwritten.
/// Callers that must cover such writers coordinate them separately.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum FsWriteIntent {
    Unconditional,
    CreateIfAbsent,
    ReplaceIfVersion { version: FsVersion },
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum FsWriteOperation {
    Create,
    Update,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct FsWriteOutcome {
    pub operation: FsWriteOperation,
    /// A committed write may require a reread when attribution of its version fails.
    pub version: Option<FsVersion>,
    pub before: Option<String>,
    pub after: String,
}

/// Conditional edits have the same concurrency scope as [`FsWriteIntent`].
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum FsEditIntent {
    Unconditional,
    ReplaceIfVersion { version: FsVersion },
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct FsLiteralEdit {
    pub old_string: String,
    pub new_string: String,
    pub replace_all: bool,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct FsEditOutcome {
    /// A committed edit may require a reread when attribution of its version fails.
    pub version: Option<FsVersion>,
    pub before: String,
    pub after: String,
}

#[derive(Clone, Debug, Eq, Hash, PartialEq)]
pub struct FsMutationOwner {
    pub session_id: SessionId,
    pub subject_id: SubjectId,
    pub workspace_id: Option<WorkspaceId>,
}

impl FsMutationOwner {
    pub fn from_call(context: &CallContext) -> Option<Self> {
        let session_id = context.session_id.as_ref().filter(|id| !id.is_empty())?;
        if context.subject_id.is_empty() {
            return None;
        }
        Some(Self {
            session_id: session_id.clone(),
            subject_id: context.subject_id.clone(),
            workspace_id: context.workspace_id.clone(),
        })
    }
}

/// Variant order is the widening order used by [`FileAccessPolicy::widens`].
#[derive(
    Clone,
    Copy,
    Debug,
    Default,
    Eq,
    Ord,
    PartialEq,
    PartialOrd,
    serde::Deserialize,
    serde::Serialize,
)]
#[serde(rename_all = "snake_case")]
pub enum FsAccessMode {
    #[default]
    ReadOnly,
    WorkspaceWrite,
    Unrestricted,
}

impl FsAccessMode {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::ReadOnly => "read-only",
            Self::WorkspaceWrite => "workspace-write",
            Self::Unrestricted => "unrestricted",
        }
    }
}

#[derive(Clone, Debug, Default, Eq, PartialEq, serde::Deserialize, serde::Serialize)]
#[serde(default, deny_unknown_fields)]
pub struct FileAccessPolicy {
    pub mode: FsAccessMode,
    pub writable_roots: Vec<PathBuf>,
    pub denied_write_roots: Vec<PathBuf>,
}

impl FileAccessPolicy {
    pub fn workspace_write(roots: impl IntoIterator<Item = PathBuf>) -> Self {
        Self {
            mode: FsAccessMode::WorkspaceWrite,
            writable_roots: roots.into_iter().collect(),
            denied_write_roots: Vec::new(),
        }
    }

    /// Whether this policy grants more than `prior`: a wider mode, an added
    /// writable root or a dropped denied root.
    pub fn widens(&self, prior: &Self) -> bool {
        self.mode > prior.mode
            || (self.mode == prior.mode
                && (!self
                    .writable_roots
                    .iter()
                    .all(|root| prior.writable_roots.contains(root))
                    || !prior
                        .denied_write_roots
                        .iter()
                        .all(|root| self.denied_write_roots.contains(root))))
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum FsErrorCode {
    NotFound,
    NotText,
    NotRegularFile,
    NotDirectory,
    PermissionDenied,
    IoError,
    Aborted,
    TooLarge,
    StaleVersion,
    NotObserved,
    EditNotFound,
    AmbiguousEdit,
    AccessDenied,
    Unavailable,
}

impl FsErrorCode {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::NotFound => "not_found",
            Self::NotText => "not_text",
            Self::NotRegularFile => "not_regular_file",
            Self::NotDirectory => "not_directory",
            Self::PermissionDenied => "permission_denied",
            Self::IoError => "io_error",
            Self::Aborted => "aborted",
            Self::TooLarge => "too_large",
            Self::StaleVersion => "stale_version",
            Self::NotObserved => "not_observed",
            Self::EditNotFound => "edit_not_found",
            Self::AmbiguousEdit => "ambiguous_edit",
            Self::AccessDenied => "access_denied",
            Self::Unavailable => "unavailable",
        }
    }

    pub fn category(self) -> ErrorCategory {
        match self {
            Self::NotFound => ErrorCategory::NotFound,
            Self::NotText
            | Self::NotRegularFile
            | Self::NotDirectory
            | Self::EditNotFound
            | Self::AmbiguousEdit => ErrorCategory::Validation,
            Self::TooLarge => ErrorCategory::ResourceExhausted,
            Self::StaleVersion | Self::NotObserved => ErrorCategory::Conflict,
            Self::PermissionDenied | Self::AccessDenied => ErrorCategory::PermissionDenied,
            Self::Aborted => ErrorCategory::Cancelled,
            Self::IoError => ErrorCategory::Internal,
            Self::Unavailable => ErrorCategory::Unavailable,
        }
    }
}

#[derive(Debug, thiserror::Error)]
#[error("{message}")]
pub struct FsError {
    pub code: FsErrorCode,
    pub message: String,
    pub access_mode: Option<FsAccessMode>,
    #[source]
    pub cause: Option<Box<dyn Error + Send + Sync>>,
}

impl FsError {
    pub fn new(code: FsErrorCode, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
            access_mode: None,
            cause: None,
        }
    }

    pub fn access_denied(mode: FsAccessMode, message: impl Into<String>) -> Self {
        Self {
            access_mode: Some(mode),
            ..Self::new(FsErrorCode::AccessDenied, message)
        }
    }

    pub fn with_cause(
        code: FsErrorCode,
        message: impl Into<String>,
        cause: impl Error + Send + Sync + 'static,
    ) -> Self {
        Self {
            cause: Some(Box::new(cause)),
            ..Self::new(code, message)
        }
    }
}
