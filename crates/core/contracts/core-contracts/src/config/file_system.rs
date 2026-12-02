//! Startup settings for the built-in local filesystem service.

use serde::{Deserialize, Serialize};
use std::path::PathBuf;

/// Configuration applied when the local filesystem plugin starts.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(default, deny_unknown_fields)]
pub struct FileSystemProfile {
    /// Default resolution directory, or the process working directory when absent.
    pub cwd: Option<PathBuf>,
    /// Maximum number of bytes in a text read or write.
    pub max_text_bytes: usize,
}

impl Default for FileSystemProfile {
    fn default() -> Self {
        Self {
            cwd: None,
            max_text_bytes: 16 * 1024 * 1024,
        }
    }
}

impl FileSystemProfile {
    pub(super) fn is_default(&self) -> bool {
        self == &Self::default()
    }
}
