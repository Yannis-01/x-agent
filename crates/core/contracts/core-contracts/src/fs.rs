//! Local filesystem identities, version guards, and operation results.

use crate::ErrorCategory;
use std::{
    error::Error,
    path::{Path, PathBuf},
};

/// A canonical path identity used to serialize writes to one target.
#[derive(Clone, Debug, Eq, Hash, PartialEq)]
pub struct FsTargetKey(PathBuf);

impl FsTargetKey {
    /// Wraps a canonical path computed by the local provider.
    pub fn new(value: impl Into<PathBuf>) -> Self {
        Self(value.into())
    }

    /// Returns the path represented by this key.
    pub fn as_path(&self) -> &Path {
        &self.0
    }
}

/// A resolved filesystem target and the path used to identify it to callers.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct FsTarget {
    key: FsTargetKey,
    display_path: PathBuf,
}

impl FsTarget {
    /// Constructs a target from a resolved key and display path.
    pub fn new(key: FsTargetKey, display_path: PathBuf) -> Self {
        Self { key, display_path }
    }

    /// Returns the identity used for comparisons and locking.
    pub fn key(&self) -> &FsTargetKey {
        &self.key
    }

    /// Returns the path suitable for diagnostics.
    pub fn display_path(&self) -> &Path {
        &self.display_path
    }
}

/// Opaque version used to detect whether one target has changed.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct FsVersion(String);

impl FsVersion {
    /// Wraps a version computed by the provider.
    pub fn new(token: impl Into<String>) -> Self {
        Self(token.into())
    }
}

/// Kind of filesystem entry returned by the metadata operation.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum FsEntryType {
    /// A regular file.
    File,
    /// A directory.
    Directory,
    /// An entry that cannot be read or written as a regular file.
    Other,
}

/// Metadata about the target at the time of inspection.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct FsStat {
    /// Version identifying the observed entry.
    pub version: FsVersion,
    /// Entry kind.
    pub kind: FsEntryType,
    /// Size in bytes.
    pub size: u64,
}

/// Text and the version read from one regular file.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct FsTextRead {
    /// Complete text within the configured limit.
    pub text: String,
    /// Version corresponding to the returned text.
    pub version: FsVersion,
}

/// Conditional writes serialize per target within one provider. External changes
/// are checked immediately before publication, with races in the final check-to-
/// replacement interval requiring coordination outside this service.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum FsWriteIntent {
    /// Publish only when there is no existing target.
    CreateIfAbsent,
    /// Replace only when the current version matches the expected version.
    ReplaceIfVersion {
        /// Version supplied by the caller.
        version: FsVersion,
    },
}

/// Operation that the provider committed.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum FsWriteOperation {
    /// A new file was created.
    Create,
    /// An existing file was replaced.
    Update,
}

/// Result of a committed write.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct FsWriteOutcome {
    /// The committed operation.
    pub operation: FsWriteOperation,
    /// A committed write may require a reread when its version cannot be attributed.
    pub version: Option<FsVersion>,
}

/// Stable failure classification shared by the provider and its callers.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum FsErrorCode {
    /// The requested path or entry is missing.
    NotFound,
    /// The file cannot be treated as UTF-8 text.
    NotText,
    /// A regular file operation was requested for a different kind of entry.
    NotRegularFile,
    /// Host filesystem permissions prevent the operation.
    PermissionDenied,
    /// The host filesystem operation failed.
    IoError,
    /// The request was cancelled before completion.
    Aborted,
    /// The operation exceeds its byte bound.
    TooLarge,
    /// The target identity or version changed.
    StaleVersion,
    /// An atomic create found an existing regular file.
    AlreadyExists,
    /// The service provider is retired.
    Unavailable,
}

impl FsErrorCode {
    /// Returns the stable error identifier.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::NotFound => "not_found",
            Self::NotText => "not_text",
            Self::NotRegularFile => "not_regular_file",
            Self::PermissionDenied => "permission_denied",
            Self::IoError => "io_error",
            Self::Aborted => "aborted",
            Self::TooLarge => "too_large",
            Self::StaleVersion => "stale_version",
            Self::AlreadyExists => "already_exists",
            Self::Unavailable => "unavailable",
        }
    }

    /// Maps the filesystem error to the common Core error category.
    pub fn category(self) -> ErrorCategory {
        match self {
            Self::NotFound => ErrorCategory::NotFound,
            Self::NotText | Self::NotRegularFile => ErrorCategory::Validation,
            Self::TooLarge => ErrorCategory::ResourceExhausted,
            Self::StaleVersion | Self::AlreadyExists => ErrorCategory::Conflict,
            Self::PermissionDenied => ErrorCategory::PermissionDenied,
            Self::Aborted => ErrorCategory::Cancelled,
            Self::IoError => ErrorCategory::Internal,
            Self::Unavailable => ErrorCategory::Unavailable,
        }
    }
}

/// A local filesystem failure and its optional underlying error.
#[derive(Debug, thiserror::Error)]
#[error("{message}")]
pub struct FsError {
    /// Stable error classification.
    pub code: FsErrorCode,
    /// Diagnostic text.
    pub message: String,
    /// Underlying I/O or runtime error, when available.
    #[source]
    pub cause: Option<Box<dyn Error + Send + Sync>>,
}

impl FsError {
    /// Constructs a filesystem failure with no underlying error.
    pub fn new(code: FsErrorCode, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
            cause: None,
        }
    }

    /// Constructs a filesystem failure and preserves its cause.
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
