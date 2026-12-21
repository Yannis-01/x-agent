//! Shared fail-soft memory domain errors.

use std::fmt;

use serde::{Deserialize, Serialize};

/// Failure kind for a memory I/O error.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct IoError {
    /// Standard error kind name.
    pub kind: String,
    /// Human-readable error message.
    pub message: String,
}

impl From<std::io::Error> for IoError {
    fn from(error: std::io::Error) -> Self {
        Self {
            kind: format!("{:?}", error.kind()).to_ascii_lowercase(),
            message: error.to_string(),
        }
    }
}

/// Unified fail-soft memory domain error.
#[derive(Debug, Clone)]
pub enum MemoryError {
    /// Scan exceeded its time budget.
    ScanTimeout,
    /// Directory is unavailable.
    DirUnavailable,
    /// Index is missing, corrupt or rebuilding.
    IndexUnavailable,
    /// Statistics file is unavailable.
    StatsUnavailable,
    /// File I/O error.
    Io(IoError),
    /// Path is outside an allowed boundary.
    PathForbidden(String),
    /// File lock retries were exhausted.
    LockFailed(String),
    /// Internal failure.
    Internal(String),
}

impl MemoryError {
    /// Stable snake_case kind used by logs and JSON.
    pub fn kind(&self) -> &'static str {
        match self {
            Self::ScanTimeout => "scan_timeout",
            Self::DirUnavailable => "dir_unavailable",
            Self::IndexUnavailable => "index_unavailable",
            Self::StatsUnavailable => "stats_unavailable",
            Self::Io(_) => "io",
            Self::PathForbidden(_) => "path_forbidden",
            Self::LockFailed(_) => "lock_failed",
            Self::Internal(_) => "internal",
        }
    }

    /// Detail message for variants carrying one.
    pub fn message(&self) -> Option<String> {
        match self {
            Self::Io(error) => Some(error.message.clone()),
            Self::PathForbidden(message) | Self::LockFailed(message) | Self::Internal(message) => {
                Some(message.clone())
            }
            _ => None,
        }
    }
}

impl fmt::Display for MemoryError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        let text = match self {
            Self::ScanTimeout => "memory scan timed out".to_owned(),
            Self::DirUnavailable => "memory directory unavailable".to_owned(),
            Self::IndexUnavailable => "memory index unavailable".to_owned(),
            Self::StatsUnavailable => "memory stats unavailable".to_owned(),
            Self::Io(error) => format!("memory io error: {}", error.message),
            Self::PathForbidden(message) => format!("path forbidden: {message}"),
            Self::LockFailed(message) => format!("memory lock failed: {message}"),
            Self::Internal(message) => format!("memory internal error: {message}"),
        };
        formatter.write_str(&text)
    }
}

impl std::error::Error for MemoryError {}

impl Serialize for MemoryError {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        use serde::ser::SerializeMap;
        let mut map =
            serializer.serialize_map(Some(if self.message().is_some() { 2 } else { 1 }))?;
        map.serialize_entry("kind", self.kind())?;
        if let Some(message) = self.message() {
            map.serialize_entry("message", &message)?;
        }
        map.end()
    }
}

impl From<std::io::Error> for MemoryError {
    fn from(error: std::io::Error) -> Self {
        Self::Io(IoError::from(error))
    }
}
