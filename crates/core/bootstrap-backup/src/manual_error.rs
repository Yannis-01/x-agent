//! 全量手动备份的错误类型。

use codeagent_plugin_session_management::storage::StorageError;
use std::io;

#[derive(Debug)]
pub enum ManualError {
    Io(io::Error),
    Busy,
    Conflict,
    Confirmation,
}

impl From<io::Error> for ManualError {
    fn from(error: io::Error) -> Self {
        Self::Io(error)
    }
}

impl ManualError {
    pub fn from_storage(error: StorageError) -> Self {
        match error {
            StorageError::Conflict(_) => Self::Conflict,
            error => Self::Io(io::Error::other(error)),
        }
    }
}

impl std::fmt::Display for ManualError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Io(_) => write!(f, "backup could not be completed"),
            Self::Busy => write!(f, "backup service is busy"),
            Self::Conflict | Self::Confirmation => {
                write!(f, "backup confirmation is invalid or conflicts")
            }
        }
    }
}

impl std::error::Error for ManualError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Io(error) => Some(error),
            Self::Busy | Self::Conflict | Self::Confirmation => None,
        }
    }
}
