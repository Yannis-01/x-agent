//! Shared parsing for file-backed agent extensions (skills and commands).
//!
//! This first delivery only understands a name, a description and the
//! Markdown body. Parameter substitution, invocation policy and other
//! frontmatter fields are deliberately deferred; both plugins use this crate
//! so their basic on-disk behaviour cannot drift.

pub mod frontmatter;
pub mod paths;

pub use frontmatter::{Frontmatter, parse_frontmatter, read_frontmatter_file};
pub use paths::{display_path, validate_command_name, validate_skill_name};

/// Maximum accepted size of one extension file before parsing is skipped.
pub const DEFAULT_MAX_FILE_BYTES: usize = 64 * 1024;

#[derive(Debug, thiserror::Error)]
pub enum AssetError {
    #[error("extension file is too large")]
    TooLarge,
    #[error("extension file is missing YAML frontmatter")]
    MissingFrontmatter,
    #[error("invalid YAML frontmatter")]
    InvalidFrontmatter(#[source] serde_yaml::Error),
    #[error("extension file is not valid UTF-8 text")]
    InvalidText,
    #[error("invalid extension name")]
    InvalidName,
    #[error("extension file could not be read")]
    Io(#[source] std::io::Error),
}

impl AssetError {
    /// A short stable reason suitable for diagnostics; never includes file contents.
    pub fn reason(&self) -> &'static str {
        match self {
            Self::TooLarge => "too_large",
            Self::MissingFrontmatter => "missing_frontmatter",
            Self::InvalidFrontmatter(_) => "invalid_frontmatter",
            Self::InvalidText => "invalid_text",
            Self::InvalidName => "invalid_name",
            Self::Io(_) => "io",
        }
    }
}

#[cfg(test)]
#[path = "../tests/unit/tests.rs"]
mod tests;
